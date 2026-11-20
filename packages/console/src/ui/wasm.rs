//! `packages/app`'s wasm-bindgen bundle: one `JsConsole`
//! wrapping a `Ctx`. Part of `ui` (alongside `ui::cli`) -- this is *a*
//! UI-layer adapter
//! over `Ctx`, not the only one, and `Ctx` itself has no idea this one
//! exists.
//!
//! **This file holds no domain logic and no tests, ever.** Every
//! method here does nothing but (a) parse hex/JSON off the wasm
//! boundary into the typed value a `Ctx` method expects, (b) call that
//! `Ctx` method, (c) map any error to `JsError`, and (d) serialize the
//! result back out. `Ctx` defines the API; this file is pure
//! boilerplate + error handling over it, never its own organizing
//! structure -- if a change here needs a test to be confident it's
//! correct, that logic belongs on `Ctx` instead. The one exception is
//! *where* to persist (`load`/`save`, below): `Ctx` has no opinion on
//! storage location at all, so picking `localStorage` specifically --
//! as opposed to `ui::cli`'s file -- is this adapter's own call, not
//! domain logic creeping in.
//!
//! Floe access goes through `floe_client::http::json::Client` (forwarded
//! by this crate's own `wasm` feature) -- no `Backend`-over-`fetch` impl
//! of our own.
//!
//! `JsConsole` also carries a `crate::Logs` alongside its `Ctx` -- see
//! that module's own doc for why it's a sibling field, not part of
//! `Ctx`. Only a handful of methods push into it (the ones with no
//! other success-signal `app.js` can render -- an add/remove that
//! fails already throws a `JsError` app.js catches and logs itself,
//! same as ever); `logsEntriesJson`/`logsClear` let `app.js` drain
//! whatever landed there into its own log view, same wording the
//! equivalent `ui::cli` command narrates.

mod cip30;

use std::collections::BTreeMap;
use std::str::FromStr;

use wasm_bindgen::prelude::*;

use cardano_sdk::{
    Address, Credential, Hash, Input, Network, NetworkId, Output, Signature, Transaction, Value,
    VerificationKey, address::kind, transaction::state,
};
use subbit_core::{Hash28, VerifyingKey};
use subbit_wallet::{Mule, Policy, Wallet};

use crate::{Ctx, Logs, ProviderEntry, SigningKeyHex};

/// Entropy comes from the host (JS `crypto.getRandomValues`); the engine
/// takes fixed-size arrays and never draws its own.
fn entropy<const N: usize>(bytes: &[u8]) -> Result<[u8; N], JsError> {
    bytes
        .try_into()
        .map_err(|_| js_err(format!("need {N} bytes of entropy, got {}", bytes.len())))
}

fn js_err<E: std::fmt::Display>(e: E) -> JsError {
    JsError::new(&e.to_string())
}

const STORAGE_KEY: &str = "subbit-console.store";

fn local_storage() -> Result<web_sys::Storage, JsError> {
    web_sys::window()
        .and_then(|w| w.local_storage().ok().flatten())
        .ok_or_else(|| js_err("localStorage unavailable"))
}

/// Accepts either bech32 text or raw hex bytes (CIP-30's own
/// `getUsedAddresses`/`getRewardAddresses`/`getChangeAddress` shape) --
/// tries bech32 first, falls back to hex.
fn parse_address(s: &str) -> Result<Address<kind::Any>, JsError> {
    if let Ok(address) = Address::<kind::Any>::from_str(s) {
        return Ok(address);
    }
    let bytes = hex::decode(s).map_err(js_err)?;
    Address::<kind::Any>::try_from(bytes.as_slice()).map_err(js_err)
}

/// Decodes a wallet-advertised address into its payment credential's
/// vkh -- `Constants.consumer`'s own type. Errors on a non-Shelley or
/// script-credential address.
#[wasm_bindgen(js_name = decodeAddressVkh)]
pub fn decode_address_vkh(address: &str) -> Result<String, JsError> {
    let shelley = parse_address(address)?
        .as_shelley()
        .ok_or_else(|| js_err("not a Shelley address"))?;
    let vkh = shelley
        .payment()
        .as_key()
        .ok_or_else(|| js_err("payment credential is a script, not a key"))?;
    Ok(vkh.to_string())
}

/// This session's submit wallet, whichever backend is currently
/// connected -- `WalletHandleError` wraps `Cip30::Error` and
/// `subbit_wallet::wallet::embedded::Error`, two unrelated types;
/// unifying them here is what lets `subbit_console::submit` stay generic over
/// `impl Wallet` instead of this crate branching on backend itself.
/// Never serialized -- a live connection (a CIP-30 `api` handle, or
/// `Embedded`'s own live `Backend`) can't survive a reload either way,
/// so there's nothing to persist here, same as `logs`.
enum WalletHandle {
    Cip30(cip30::Cip30),
    Embedded(subbit_wallet::Embedded<floe_client::http::json::Client>),
}

/// What the session holds: the connected wallet, wrapped so every submission is
/// tracked and followed to resolution.
type ConsoleMule = Mule<WalletHandle, floe_client::http::json::Client>;

#[derive(Debug, thiserror::Error)]
enum WalletHandleError {
    #[error(transparent)]
    Cip30(#[from] cip30::Error),
    #[error(transparent)]
    Embedded(#[from] subbit_wallet::wallet::embedded::Error),
}

impl subbit_wallet::Classify for WalletHandleError {
    fn rejection(&self) -> subbit_floe::Rejection {
        match self {
            WalletHandleError::Cip30(e) => e.rejection(),
            WalletHandleError::Embedded(e) => e.rejection(),
        }
    }
}

impl Wallet for WalletHandle {
    type Error = WalletHandleError;

    async fn network_id(&self) -> Result<NetworkId, Self::Error> {
        Ok(match self {
            WalletHandle::Cip30(w) => w.network_id().await?,
            WalletHandle::Embedded(w) => w.network_id().await?,
        })
    }

    async fn change_address(&self) -> Result<Address<kind::Any>, Self::Error> {
        Ok(match self {
            WalletHandle::Cip30(w) => w.change_address().await?,
            WalletHandle::Embedded(w) => w.change_address().await?,
        })
    }

    async fn utxos(
        &mut self,
        value: Option<Value<u64>>,
    ) -> Result<Option<BTreeMap<Input, Output>>, Self::Error> {
        Ok(match self {
            WalletHandle::Cip30(w) => w.utxos(value).await?,
            WalletHandle::Embedded(w) => w.utxos(value).await?,
        })
    }

    async fn sign_tx(
        &self,
        tx: &Transaction<state::ReadyForSigning>,
    ) -> Result<(VerificationKey, Signature), Self::Error> {
        Ok(match self {
            WalletHandle::Cip30(w) => w.sign_tx(tx).await?,
            WalletHandle::Embedded(w) => w.sign_tx(tx).await?,
        })
    }

    async fn submit(
        &mut self,
        tx: &Transaction<state::ReadyForSigning>,
    ) -> Result<Hash<32>, Self::Error> {
        Ok(match self {
            WalletHandle::Cip30(w) => w.submit(tx).await?,
            WalletHandle::Embedded(w) => w.submit(tx).await?,
        })
    }
}

/// `fmt::short`: `abcd1234…ef5678` for a long hash.
#[wasm_bindgen(js_name = fmtShort)]
pub fn fmt_short(s: &str) -> String {
    crate::fmt_short(s)
}

/// `fmt::duration`: `15m`, `2h 5m` from milliseconds.
#[wasm_bindgen(js_name = fmtDuration)]
pub fn fmt_duration(ms: u64) -> String {
    crate::fmt_duration(ms)
}

#[wasm_bindgen]
pub struct JsConsole {
    ctx: Ctx,
    /// Never serialized, never persisted -- a fresh page load (or
    /// `new`/`load` call) always starts with an empty log, same as
    /// `ui::cli` starting a fresh `Logs` on every invocation. See
    /// `crate::logs`'s own doc.
    logs: Logs,
    /// This session's submit wallet -- `None` until `connectCip30`/
    /// `connectEmbedded` is called. See `WalletHandle`'s own doc on why
    /// it's never persisted.
    wallet: Option<ConsoleMule>,
    /// `connectCip30`'s own externally-discovered vkh. CIP-30 never
    /// hands its signing key to this console, only the live `api`
    /// object `wallet` already wraps -- so unlike the embedded
    /// wallet's own vkh (`Ctx::wallet_vkh`, always derivable straight
    /// from key material this console already holds), this is the one
    /// fact about the connected signer `app.js` has to hand in itself.
    /// Session-only, same as `wallet` above -- never serialized into
    /// `Ctx`, and cleared by `disconnectWallet` right alongside it.
    cip30_vkh: Option<Hash28>,
}

#[wasm_bindgen]
impl JsConsole {
    /// `json`, when given, is an explicit backup blob (the Data
    /// Management "Import" button's uploaded file text) -- *not* how
    /// routine startup loads; see `load`/`save` for that. Deliberately
    /// a plain `serde_json` call here, not a `Ctx` method: the format
    /// (JSON, for a downloadable/uploadable file) is this boundary's
    /// own decision, same reasoning as every other `*Json` method in
    /// this file.
    #[wasm_bindgen(constructor)]
    pub fn new(json: Option<String>) -> Result<JsConsole, JsError> {
        let ctx = match json {
            Some(json) => serde_json::from_str(&json).map_err(js_err)?,
            None => Ctx::default(),
        };
        Ok(JsConsole {
            ctx,
            logs: Logs::default(),
            wallet: None,
            cip30_vkh: None,
        })
    }

    /// Routine startup: reads directly from `localStorage` -- a static
    /// call (`JsConsole.load()` in JS), not the constructor, since it
    /// takes no payload at all. `Ctx` itself has no opinion on *where*
    /// this comes from; that choice (and the JSON format) lives here,
    /// this boundary's own decision. Missing key -> a fresh default,
    /// not an error (first run).
    #[wasm_bindgen(js_name = load)]
    pub fn load() -> Result<JsConsole, JsError> {
        let storage = local_storage()?;
        let ctx = match storage
            .get_item(STORAGE_KEY)
            .map_err(|_| js_err("localStorage.getItem failed"))?
        {
            Some(text) => serde_json::from_str(&text).map_err(js_err)?,
            None => Ctx::default(),
        };
        Ok(JsConsole {
            ctx,
            logs: Logs::default(),
            wallet: None,
            cip30_vkh: None,
        })
    }

    /// Is there a persisted store at all? `load` treats a missing key as a
    /// fresh default; this lets the host tell a first run (offer setup,
    /// or an import) from a returning user. No store is created by asking.
    #[wasm_bindgen(js_name = exists)]
    pub fn exists() -> bool {
        local_storage()
            .ok()
            .and_then(|s| s.get_item(STORAGE_KEY).ok().flatten())
            .is_some()
    }

    /// The persisted store's raw text, exactly as stored -- for when `load`
    /// cannot parse it: the host offers it as a download so nothing is lost
    /// before the user decides what to do.
    #[wasm_bindgen(js_name = rawStored)]
    pub fn raw_stored() -> Option<String> {
        local_storage()
            .ok()
            .and_then(|s| s.get_item(STORAGE_KEY).ok().flatten())
    }

    /// Forget the persisted store entirely: afterwards `exists` is false and
    /// the next `load` is a first run. The in-memory console is untouched;
    /// the host replaces it and must not `save` it back until setup is done.
    #[wasm_bindgen(js_name = erase)]
    pub fn erase() -> Result<(), JsError> {
        local_storage()?
            .remove_item(STORAGE_KEY)
            .map_err(|_| js_err("localStorage.removeItem failed"))
    }

    /// Routine persistence: writes directly to `localStorage` -- call
    /// this after every mutation.
    #[wasm_bindgen(js_name = save)]
    pub fn save(&self) -> Result<(), JsError> {
        let storage = local_storage()?;
        let text = serde_json::to_string(&self.ctx).map_err(js_err)?;
        storage
            .set_item(STORAGE_KEY, &text)
            .map_err(|_| js_err("localStorage.setItem failed"))
    }

    /// The whole store, JSON-encoded -- for the Data Management
    /// "Export" button's downloadable backup file. Not the routine
    /// persistence path (`save`) -- see `new`'s own doc.
    #[wasm_bindgen(js_name = toJson)]
    pub fn to_json(&self) -> Result<String, JsError> {
        serde_json::to_string(&self.ctx).map_err(js_err)
    }

    /// Whatever narration has accumulated since the last `logsClear`
    /// -- `app.js` drains this after calling a method that might have
    /// pushed into it and renders each entry into the page's log view,
    /// same wording `ui::cli`'s equivalent command narrates.
    #[wasm_bindgen(js_name = logsEntriesJson)]
    pub fn logs_entries_json(&self) -> String {
        serde_json::to_string(self.logs.entries()).expect("Entry serialization is infallible")
    }

    #[wasm_bindgen(js_name = logsClear)]
    pub fn logs_clear(&mut self) {
        self.logs.clear();
    }

    // --- Keyring -----------------------------------------------------

    #[wasm_bindgen(js_name = keyringAdd)]
    pub fn keyring_add(
        &mut self,
        label: &str,
        key_hex: &str,
        is_consumer: bool,
        is_iou: bool,
        is_provider: bool,
    ) -> Result<(), JsError> {
        let key = SigningKeyHex::from_str(key_hex).map_err(js_err)?;
        self.ctx
            .keyring_add(label.to_string(), key, is_consumer, is_iou, is_provider)
            .map_err(js_err)
    }

    #[wasm_bindgen(js_name = keyringGenerate)]
    pub fn keyring_generate(
        &mut self,
        label: &str,
        is_consumer: bool,
        is_iou: bool,
        is_provider: bool,
        seed: &[u8],
    ) -> Result<String, JsError> {
        let key = self
            .ctx
            .keyring_generate(
                label.to_string(),
                is_consumer,
                is_iou,
                is_provider,
                entropy(seed)?,
            )
            .map_err(js_err)?;
        self.logs.info(format!("generated key under label {label}"));
        Ok(hex::encode(key.to_bytes()))
    }

    #[wasm_bindgen(js_name = keyringRemove)]
    pub fn keyring_remove(&mut self, label: &str) -> bool {
        self.ctx.keyring_remove(label)
    }

    #[wasm_bindgen(js_name = keyringLabelsJson)]
    pub fn keyring_labels_json(&self) -> String {
        serde_json::to_string(&self.ctx.keyring_labels())
            .expect("String serialization is infallible")
    }

    // --- Consumers -----------------------------------------------------

    #[wasm_bindgen(js_name = consumersAdd)]
    pub fn consumers_add(&mut self, label: &str, vkh_hex: &str) -> Result<(), JsError> {
        let vkh = Hash28::from_str(vkh_hex).map_err(js_err)?;
        self.ctx
            .consumers_add(label.to_string(), vkh)
            .map_err(js_err)
    }

    #[wasm_bindgen(js_name = consumersRemove)]
    pub fn consumers_remove(&mut self, label: &str) -> bool {
        self.ctx.consumers_remove(label)
    }

    #[wasm_bindgen(js_name = consumersEffectiveJson)]
    pub fn consumers_effective_json(&self) -> String {
        serde_json::to_string(&self.ctx.consumers_effective()).expect("serialization is infallible")
    }

    // --- IouKeys ---------------------------------------------------------

    #[wasm_bindgen(js_name = iouAdd)]
    pub fn iou_add(&mut self, label: &str, key_hex: &str) -> Result<(), JsError> {
        let key = VerifyingKey::from_str(key_hex).map_err(js_err)?;
        self.ctx.iou_add(label.to_string(), key).map_err(js_err)
    }

    #[wasm_bindgen(js_name = iouRemove)]
    pub fn iou_remove(&mut self, label: &str) -> bool {
        self.ctx.iou_remove(label)
    }

    #[wasm_bindgen(js_name = iouEffectiveJson)]
    pub fn iou_effective_json(&self) -> String {
        serde_json::to_string(&self.ctx.iou_effective()).expect("serialization is infallible")
    }

    // --- Providers ---------------------------------------------------

    #[wasm_bindgen(js_name = providersRemove)]
    pub fn providers_remove(&mut self, label: &str) -> bool {
        self.ctx.providers_remove(label)
    }

    /// Provider book rows for display (`label, base_url, has_terms, fetched_text`).
    #[wasm_bindgen(js_name = providersRowsJson)]
    pub fn providers_rows_json(&self) -> String {
        serde_json::to_string(&self.ctx.providers_rows()).expect("serialization is infallible")
    }

    #[wasm_bindgen(js_name = providersJson)]
    pub fn providers_json(&self) -> String {
        serde_json::to_string(&self.ctx.providers_list())
            .expect("ProviderEntry serialization is infallible")
    }

    #[wasm_bindgen(js_name = providersByProviderJson)]
    pub fn providers_by_provider_json(&self, provider_hex: &str) -> Result<String, JsError> {
        let provider = Hash28::from_str(provider_hex).map_err(js_err)?;
        serde_json::to_string(&self.ctx.providers_by_provider(&provider)).map_err(js_err)
    }

    #[wasm_bindgen(js_name = reconcileJson)]
    pub fn reconcile_json(&self, constants_json: &str) -> Result<String, JsError> {
        let constants: subbit_l1_dto::Constants =
            serde_json::from_str(constants_json).map_err(js_err)?;
        serde_json::to_string(&self.ctx.reconcile(&constants)).map_err(js_err)
    }

    // --- Whitelisted validators -------------------------------------

    #[wasm_bindgen(js_name = whitelistAdd)]
    pub fn whitelist_add(&mut self, script_hash_hex: &str) -> Result<(), JsError> {
        let hash = Hash::<28>::from_str(script_hash_hex).map_err(js_err)?;
        self.ctx.whitelist_add(hash);
        Ok(())
    }

    #[wasm_bindgen(js_name = whitelistRemove)]
    pub fn whitelist_remove(&mut self, script_hash_hex: &str) -> Result<bool, JsError> {
        let hash = Hash::<28>::from_str(script_hash_hex).map_err(js_err)?;
        Ok(self.ctx.whitelist_remove(&hash))
    }

    #[wasm_bindgen(js_name = whitelistJson)]
    pub fn whitelist_json(&self) -> String {
        serde_json::to_string(self.ctx.whitelist()).expect("String serialization is infallible")
    }

    // --- Queue --------------------------------------------------------

    #[wasm_bindgen(js_name = queueOpensJson)]
    pub fn queue_opens_json(&self) -> String {
        serde_json::to_string(self.ctx.queue_opens()).expect("Open serialization is infallible")
    }

    #[wasm_bindgen(js_name = queueWillsJson)]
    pub fn queue_wills_json(&self) -> String {
        let pairs: Vec<_> = self.ctx.queue_wills().into_iter().collect();
        serde_json::to_string(&pairs).expect("Will serialization is infallible")
    }

    #[wasm_bindgen(js_name = queueDropIntent)]
    pub fn queue_drop_intent(&mut self, tx_hash_hex: &str, index: u64) -> Result<bool, JsError> {
        let hash = Hash::<32>::from_str(tx_hash_hex).map_err(js_err)?;
        Ok(self.ctx.queue_drop_intent(&Input::new(hash, index)))
    }

    /// Drops the queued action(s) on `channel` (an actions row's `channel`).
    #[wasm_bindgen(js_name = queueDropAction)]
    pub fn queue_drop_action(&mut self, channel: &str) -> u32 {
        self.ctx.queue_drop_action(channel) as u32
    }

    #[wasm_bindgen(js_name = queueDropAllIntents)]
    pub fn queue_drop_all_intents(&mut self) {
        self.ctx.queue_drop_all_intents();
    }

    #[wasm_bindgen(js_name = queueDropOpen)]
    pub fn queue_drop_open(&mut self, keytag: &str) -> bool {
        self.ctx.queue_drop_open(keytag)
    }

    #[wasm_bindgen(js_name = queueDropAllOpens)]
    pub fn queue_drop_all_opens(&mut self) {
        self.ctx.queue_drop_all_opens();
    }

    // --- Submit wallet (Tx tab) ---------------------------------------------
    //
    // `app.js`'s `wallet-connect` handler still does CIP-30's own
    // `enable()`/network-check/address-derivation dance itself (none of
    // that moved here) -- it just hands the resulting `api` object over
    // once connected. `submit` is the one path both backends share from
    // there on; see `submit`'s own module doc for its three stages
    // (allocation, sign + aggregate witnesses, submit) and why that
    // fixes a real bug, not just moves code around.

    /// `vkh_hex`: `decodeAddressVkh`'s own output against whichever
    /// address `app.js`'s connect handler already resolved -- handed
    /// in, not re-derived here, since Rust has no visibility into the
    /// CIP-30 `api` object's addresses beyond what `Wallet::
    /// change_address` can tell it (async, and not this vkh's own
    /// network-bearing form). See `cip30_vkh`'s own doc on why this is
    /// the one piece of signer identity `app.js` has to hand over.
    #[wasm_bindgen(js_name = connectCip30)]
    pub async fn connect_cip30(&mut self, api: JsValue, vkh_hex: &str) -> Result<(), JsError> {
        let vkh = Hash28::from(<[u8; 28]>::from(
            Hash::<28>::from_str(vkh_hex).map_err(js_err)?,
        ));
        self.wallet = Some(
            self.submitter(WalletHandle::Cip30(cip30::Cip30::new(api)))
                .await?,
        );
        self.cip30_vkh = Some(vkh);
        Ok(())
    }

    /// `channels_lineage`'s own `active_signer` input -- whichever
    /// backend is currently connected, resolved to its own vkh.
    /// `Embedded`'s is always derivable from `Ctx` itself (no
    /// connection needed to know it, see `Ctx::wallet_vkh`'s own doc);
    /// CIP-30's is `cip30_vkh`, the one fact `app.js` had to hand in at
    /// `connectCip30` time.
    fn active_signer_vkh(&self) -> Option<Hash28> {
        match self.wallet.as_ref()?.wallet() {
            WalletHandle::Cip30(_) => self.cip30_vkh,
            WalletHandle::Embedded(_) => self.ctx.wallet_vkh(),
        }
    }

    /// What the connected wallet holds, for display: its address, lovelace,
    /// utxo count and number of distinct native assets. `None` when no
    /// wallet is connected. Same for both backends, so the UI never has to
    /// know which one it is talking to.
    #[wasm_bindgen(js_name = walletInfoJson)]
    pub async fn wallet_info_json(&mut self) -> Result<Option<String>, JsError> {
        let Some(wallet) = self.wallet.as_mut() else {
            return Ok(None);
        };
        let backend = match wallet.wallet() {
            WalletHandle::Cip30(_) => "cip30",
            WalletHandle::Embedded(_) => "embedded",
        };
        let address = wallet.change_address().await.map_err(js_err)?.to_string();
        let utxos = wallet
            .utxos(None)
            .await
            .map_err(js_err)?
            .unwrap_or_default();
        let lovelace: u64 = utxos.values().map(|o| o.value().lovelace()).sum();
        let assets: usize = utxos
            .values()
            .flat_map(|o| o.value().assets().values().map(|m| m.len()))
            .sum();
        Ok(Some(
            serde_json::json!({
                "backend": backend,
                "address": address,
                "lovelace": lovelace,
                "utxos": utxos.len(),
                "assets": assets,
            })
            .to_string(),
        ))
    }

    #[wasm_bindgen(js_name = disconnectWallet)]
    pub fn disconnect_wallet(&mut self) {
        self.wallet = None;
        self.cip30_vkh = None;
    }

    // --- Config ---------------------------------------------------------------

    #[wasm_bindgen(js_name = configJson)]
    pub fn config_json(&self) -> String {
        serde_json::to_string(self.ctx.config()).expect("Config serialization is infallible")
    }

    #[wasm_bindgen(js_name = configSetFloe)]
    pub fn config_set_floe(&mut self, url: &str, network: &str) -> Result<(), JsError> {
        self.ctx
            .config_set_floe(url.to_string(), network.to_string())
            .map_err(js_err)
    }

    #[wasm_bindgen(js_name = configSetProviderMode)]
    pub fn config_set_provider_mode(&mut self, on: bool) {
        self.ctx.config_set_provider_mode(on);
    }

    /// CIP-30 `getNetworkId()` against the configured network.
    #[wasm_bindgen(js_name = walletNetworkOk)]
    pub fn wallet_network_ok(&self, cip30_network_id: u8) -> bool {
        self.ctx.config().matches_wallet_network(cip30_network_id)
    }

    // --- Floe snapshot ----------------------------------------------------------

    /// Wraps a connected wallet so what it submits is tracked and followed to landing.
    async fn submitter(&self, handle: WalletHandle) -> Result<ConsoleMule, JsError> {
        Ok(Mule::new(
            handle,
            self.floe().await?,
            Policy::QUICK,
            crate::sleep::clock(),
        ))
    }

    async fn floe(&self) -> Result<floe_client::http::json::Client, JsError> {
        floe_client::http::json::Client::connect(&self.ctx.config().floe_url)
            .await
            .map_err(js_err)
    }

    /// Fetches a fresh snapshot (`Ctx::refresh`); returns the live txo count.
    #[wasm_bindgen(js_name = refresh)]
    pub async fn refresh(&mut self) -> Result<u32, JsError> {
        let mut client = self.floe().await?;
        let n = self.ctx.refresh(&mut client).await.map_err(js_err)?;
        Ok(n as u32)
    }

    /// `lineageJson`, flattened to table rows (`LineageView::rows`).
    #[wasm_bindgen(js_name = channelRowsJson)]
    pub fn channel_rows_json(&self, default_confirmation_depth: u32) -> Result<String, JsError> {
        let view = self
            .ctx
            .lineage(default_confirmation_depth, self.active_signer_vkh())
            .map_err(js_err)?;
        serde_json::to_string(&view.rows()).map_err(js_err)
    }

    #[wasm_bindgen(js_name = lineageJson)]
    pub fn lineage_json(&self, default_confirmation_depth: u32) -> Result<String, JsError> {
        let view = self
            .ctx
            .lineage(default_confirmation_depth, self.active_signer_vkh())
            .map_err(js_err)?;
        serde_json::to_string(&view).map_err(js_err)
    }

    // --- Providers ----------------------------------------------------------------

    /// Plain GET of the provider's well-known terms; parsing and saving
    /// is `Ctx::providers_ingest`.
    #[wasm_bindgen(js_name = providersFetch)]
    pub async fn providers_fetch(&mut self, label: &str, base_url: &str) -> Result<(), JsError> {
        let response = gloo_net::http::Request::get(&Ctx::providers_terms_url(base_url))
            .send()
            .await
            .map_err(js_err)?;
        if !response.ok() {
            return Err(js_err(format!("http {}", response.status())));
        }
        let body = response.text().await.map_err(js_err)?;
        let now = (js_sys::Date::now() / 1000.0) as u64;
        self.ctx
            .providers_ingest(label.to_string(), base_url.to_string(), &body, now)
            .map_err(js_err)?;
        self.logs.info(format!("fetched + saved provider {label}"));
        Ok(())
    }

    /// `manual_json`: `ManualTerms` -- `{provider, asset?, close_period_secs, confirmation_depth}`.
    #[wasm_bindgen(js_name = providersSetManual)]
    pub fn providers_set_manual(
        &mut self,
        label: &str,
        base_url: &str,
        manual_json: &str,
    ) -> Result<(), JsError> {
        let terms = serde_json::from_str(manual_json).map_err(js_err)?;
        self.ctx
            .providers_set_manual(label.to_string(), base_url.to_string(), terms);
        self.logs
            .info(format!("saved provider {label} (manual terms)"));
        Ok(())
    }

    #[wasm_bindgen(js_name = providersSetUrl)]
    pub fn providers_set_url(&mut self, label: &str, base_url: &str) {
        self.ctx.providers_set(
            label.to_string(),
            ProviderEntry {
                base_url: base_url.to_string(),
                terms: None,
                fetched_at: None,
            },
        );
    }

    // --- Asset classes ----------------------------------------------------------------

    #[wasm_bindgen(js_name = assetsJson)]
    pub fn assets_json(&self) -> String {
        serde_json::to_string(self.ctx.assets_saved()).expect("serialization is infallible")
    }

    /// `asset_json`: `"Lovelace"` or `{"Native":{"hash":..,"name":..}}`.
    #[wasm_bindgen(js_name = assetsSet)]
    pub fn assets_set(
        &mut self,
        asset_json: &str,
        symbol: &str,
        decimals: u8,
    ) -> Result<(), JsError> {
        let asset = serde_json::from_str(asset_json).map_err(js_err)?;
        self.ctx
            .assets_set(asset, symbol.to_string(), decimals)
            .map_err(js_err)
    }

    #[wasm_bindgen(js_name = assetsRemove)]
    pub fn assets_remove(&mut self, asset_json: &str) -> Result<bool, JsError> {
        let asset = serde_json::from_str(asset_json).map_err(js_err)?;
        Ok(self.ctx.assets_remove(&asset))
    }

    /// `n` of `asset_json` as a person reads it (`10.5 usd`).
    #[wasm_bindgen(js_name = amountText)]
    pub fn amount_text(&self, asset_json: &str, n: u64) -> Result<String, JsError> {
        let asset = serde_json::from_str(asset_json).map_err(js_err)?;
        Ok(self.ctx.amount_text(&asset, n))
    }

    // --- Staging ----------------------------------------------------------------------

    /// Queues an Open by labels (`Ctx::stage_open`); returns its keytag.
    /// `consumer_hex`: the CIP-30 wallet's vkh or a known consumer; absent means the embedded wallet.
    #[wasm_bindgen(js_name = queueOpen)]
    pub fn queue_open(
        &mut self,
        tag: &str,
        is_tag_unicode: bool,
        provider_label: &str,
        iou_label: &str,
        consumer_hex: Option<String>,
        amount: u64,
    ) -> Result<String, JsError> {
        let consumer = match consumer_hex {
            Some(hex) => Hash28::from_str(&hex).map_err(js_err)?,
            None => self.ctx.resolve_consumer(None).map_err(js_err)?,
        };
        let (tag, is_tag_unicode) = crate::parse_tag(tag, Some(is_tag_unicode)).map_err(js_err)?;
        let keytag = self
            .ctx
            .queue_open(crate::OpenRequest {
                tag,
                is_tag_unicode,
                provider: provider_label.to_string(),
                iou: iou_label.to_string(),
                consumer,
                amount,
            })
            .map_err(js_err)?;
        self.logs.info(format!("queued open {keytag}"));
        Ok(keytag)
    }

    /// `want_json`: a `subbit_tx::step::Want` -- `"Close"`, `"Elapse"`,
    /// `"End"` or `{"Add":{"amount":n}}`. Queued by keytag, so it
    /// survives a refresh. Returns the name of the action it replaced, if any.
    #[wasm_bindgen(js_name = queueWant)]
    pub fn queue_want(&mut self, keytag: &str, want_json: &str) -> Result<Option<String>, JsError> {
        let want = serde_json::from_str(want_json).map_err(js_err)?;
        let replaced = self.ctx.queue_want(keytag, want).map_err(js_err)?;
        Ok(replaced.map(String::from))
    }

    /// A tag from 8 bytes of host entropy (`crypto.getRandomValues`).
    #[wasm_bindgen(js_name = newTag)]
    pub fn new_tag(entropy_bytes: &[u8]) -> Result<String, JsError> {
        Ok(Ctx::new_tag(entropy(entropy_bytes)?).to_string())
    }

    /// A typed amount as base units, in `asset_json`'s class (`5 ₳`, `5000000`).
    #[wasm_bindgen(js_name = parseAmount)]
    pub fn parse_amount(&self, asset_json: &str, input: &str) -> Result<u64, JsError> {
        let asset = serde_json::from_str(asset_json).map_err(js_err)?;
        self.ctx.parse_amount(&asset, input).map_err(js_err)
    }

    /// `parseAmount` in the asset a provider's terms ask for.
    #[wasm_bindgen(js_name = parseOpenAmount)]
    pub fn parse_open_amount(&self, provider_label: &str, input: &str) -> Result<u64, JsError> {
        self.ctx
            .parse_open_amount(provider_label, input)
            .map_err(js_err)
    }

    /// `parseAmount` in a known channel's asset.
    #[wasm_bindgen(js_name = parseChannelAmount)]
    pub fn parse_channel_amount(&self, keytag: &str, input: &str) -> Result<u64, JsError> {
        self.ctx.parse_channel_amount(keytag, input).map_err(js_err)
    }

    /// Show a channel's tag as text (`true`) or hex.
    #[wasm_bindgen(js_name = channelSetTagUnicode)]
    pub fn channel_set_tag_unicode(&mut self, keytag: &str, on: bool) {
        self.ctx.channel_set_tag_unicode(keytag, on);
    }

    #[wasm_bindgen(js_name = queueJson)]
    pub fn queue_json(&self) -> String {
        serde_json::to_string(&self.ctx.queue_view())
            .expect("QueueView serialization is infallible")
    }

    // --- Provider mode (Settings toggle) -----------------------------------------------

    /// `Ctx::claim_rows` as JSON: `[{keytag, tx_oref, queued, error}]`.
    #[wasm_bindgen(js_name = claim)]
    pub fn claim(
        &mut self,
        keytag: &str,
        amount: u64,
        signature_hex: &str,
    ) -> Result<String, JsError> {
        let signature = subbit_core::Signature::from_str(signature_hex).map_err(js_err)?;
        let rows = self
            .ctx
            .claim_rows(keytag, None, amount, signature)
            .map_err(js_err)?;
        serde_json::to_string(&rows).map_err(js_err)
    }

    /// `Ctx::claim_lines`: a batch, one `keytag,tx_oref,amount,signature` per line.
    #[wasm_bindgen(js_name = claimMany)]
    pub fn claim_many(&mut self, text: &str) -> Result<String, JsError> {
        let rows = self.ctx.claim_lines(text).map_err(js_err)?;
        serde_json::to_string(&rows).map_err(js_err)
    }

    /// Queues a `Sub` (`settle = false`) or `Settle` on one channel; JSON `ClaimOutcome`.
    #[wasm_bindgen(js_name = queueIou)]
    pub fn queue_iou(
        &mut self,
        settle: bool,
        keytag: &str,
        amount: u64,
        signature_hex: &str,
    ) -> Result<String, JsError> {
        let signature = subbit_core::Signature::from_str(signature_hex).map_err(js_err)?;
        let outcome = if settle {
            self.ctx.settle(keytag, None, amount, signature)
        } else {
            self.ctx.sub(keytag, None, amount, signature)
        };
        serde_json::to_string(&outcome.map_err(js_err)?).map_err(js_err)
    }

    // --- Submit wallet (Tx tab) ---------------------------------------------------------

    /// Connects this session's own embedded key as the submit wallet --
    /// fails if no key is configured.
    #[wasm_bindgen(js_name = connectEmbedded)]
    pub async fn connect_embedded(&mut self) -> Result<(), JsError> {
        let network = self.ctx.config().network_id().map_err(js_err)?;
        let client = self.floe().await?;
        let store = self.ctx.wallet_export();
        let embedded =
            subbit_wallet::Embedded::from_store(&store, client, network).map_err(js_err)?;
        self.wallet = Some(self.submitter(WalletHandle::Embedded(embedded)).await?);
        Ok(())
    }

    /// `Ctx::upload_reference_script`: at `address`, else the wallet's own.
    #[wasm_bindgen(js_name = uploadReferenceScript)]
    pub async fn upload_reference_script(
        &mut self,
        address: Option<String>,
    ) -> Result<String, JsError> {
        let network = self.ctx.config().network.clone();
        let address = address.map(|a| parse_address(&a)).transpose()?;
        let wallet = self
            .wallet
            .as_mut()
            .ok_or_else(|| js_err("no wallet connected"))?;
        let hash = crate::upload_reference_script(wallet, &network, address)
            .await
            .map_err(js_err)?;
        Ok(hash.to_string())
    }

    #[wasm_bindgen(js_name = teardownReferenceScript)]
    pub async fn teardown_reference_script(&mut self) -> Result<String, JsError> {
        let network = self.ctx.config().network.clone();
        let wallet = self
            .wallet
            .as_mut()
            .ok_or_else(|| js_err("no wallet connected"))?;
        let hash = crate::teardown_reference_script(wallet, &network)
            .await
            .map_err(js_err)?;
        Ok(hash.to_string())
    }

    /// A plain payment from the connected wallet; `amount` as typed (`5 ₳`).
    #[wasm_bindgen(js_name = sendPayment)]
    pub async fn send_payment(&mut self, address: &str, amount: &str) -> Result<String, JsError> {
        let network = self.ctx.config().network.clone();
        let lovelace = self
            .ctx
            .parse_amount(&subbit_core::Asset::Lovelace, amount)
            .map_err(js_err)?;
        let to = parse_address(address)?;
        let wallet = self
            .wallet
            .as_mut()
            .ok_or_else(|| js_err("no wallet connected"))?;
        let hash = crate::send_payment(wallet, &network, to, lovelace)
            .await
            .map_err(js_err)?;
        Ok(hash.to_string())
    }

    /// Moves everything but `margin` to `address`, in as many txs as it takes;
    /// returns how many.
    #[wasm_bindgen(js_name = sweep)]
    pub async fn sweep(&mut self, address: &str, margin: &str) -> Result<u32, JsError> {
        let network = self.ctx.config().network.clone();
        let margin = self
            .ctx
            .parse_amount(&subbit_core::Asset::Lovelace, margin)
            .map_err(js_err)?;
        let to = parse_address(address)?;
        let wallet = self
            .wallet
            .as_mut()
            .ok_or_else(|| js_err("no wallet connected"))?;
        let txs = crate::sweep(wallet, &network, to, 30, margin)
            .await
            .map_err(js_err)?;
        Ok(txs as u32)
    }

    /// Refresh, resolve the reference script, build, sign, submit and wait
    /// for landing (`submit::sync_and_submit`).
    #[wasm_bindgen(js_name = submit)]
    pub async fn submit(&mut self) -> Result<String, JsError> {
        let mut client = self.floe().await?;
        let wallet = self
            .wallet
            .as_mut()
            .ok_or_else(|| js_err("no wallet connected"))?;
        let hash = crate::sync_and_submit(wallet, &mut client, &mut self.ctx)
            .await
            .map_err(js_err)?;
        Ok(hash.to_string())
    }

    // --- Embedded wallet (Settings tab) -----------------------------------

    #[wasm_bindgen(js_name = walletViewJson)]
    pub fn wallet_view_json(&self) -> String {
        serde_json::to_string(&self.ctx.wallet_view())
            .expect("WalletView serialization is infallible")
    }

    #[wasm_bindgen(js_name = walletGenerate)]
    pub fn wallet_generate(&mut self, seed: &[u8]) -> Result<String, JsError> {
        Ok(subbit_wallet::reveal_hex(
            &self.ctx.wallet_generate(entropy(seed)?),
        ))
    }

    #[wasm_bindgen(js_name = walletImport)]
    pub fn wallet_import(&mut self, key_hex: &str) -> Result<(), JsError> {
        self.ctx.wallet_import(key_hex).map_err(js_err)?;
        self.logs.info("embedded wallet key imported");
        Ok(())
    }

    #[wasm_bindgen(js_name = walletSetDelegation)]
    pub fn wallet_set_delegation(&mut self, credential_hex: &str) -> Result<(), JsError> {
        let hash = Hash::<28>::from_str(credential_hex).map_err(js_err)?;
        self.ctx.wallet_set_delegation(Credential::from_key(hash));
        Ok(())
    }

    #[wasm_bindgen(js_name = walletClearDelegation)]
    pub fn wallet_clear_delegation(&mut self) {
        self.ctx.wallet_clear_delegation();
    }

    #[wasm_bindgen(js_name = walletScrub)]
    pub fn wallet_scrub(&mut self) {
        self.ctx.wallet_scrub();
        self.logs.info("embedded wallet scrubbed");
    }

    #[wasm_bindgen(js_name = walletReveal)]
    pub fn wallet_reveal(&mut self) -> Option<String> {
        let key = self.ctx.wallet_reveal();
        if key.is_none() {
            self.logs.info("reveal: no key configured");
        }
        key.map(|key| subbit_wallet::reveal_hex(&key))
    }

    #[wasm_bindgen(js_name = walletExportJson)]
    pub fn wallet_export_json(&self) -> Result<String, JsError> {
        serde_json::to_string(&self.ctx.wallet_export()).map_err(js_err)
    }

    #[wasm_bindgen(js_name = walletAddress)]
    pub fn wallet_address(&self, network: &str) -> Result<Option<String>, JsError> {
        let network = NetworkId::from(Network::try_from(network).map_err(js_err)?);
        Ok(self.ctx.wallet_address(network).map(|a| a.to_string()))
    }
}
