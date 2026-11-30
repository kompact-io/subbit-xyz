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

fn js_bytes(batches: Vec<crate::Batch>) -> js_sys::Array {
    batches
        .iter()
        .map(|b| JsValue::from(js_sys::Uint8Array::from(b.encode().as_slice())))
        .collect()
}

/// The lineage sync service (`crate::Syncer`), for a Web Worker with its
/// own instance of this module: it never touches a `JsConsole`, so nothing
/// it does (fetching, decoding, the local Floe-mode ingest) runs on the
/// page's thread or borrows the page's console. What it syncs reaches the
/// page as `Batch` bytes, for `JsConsole.syncMerge`. Its host runs one call
/// at a time.
#[wasm_bindgen]
pub struct JsSync {
    syncer: crate::Syncer,
}

#[wasm_bindgen]
impl JsSync {
    /// `config_json`: `JsConsole.syncConfigJson()`.
    #[wasm_bindgen(constructor)]
    pub fn new(config_json: &str) -> Result<JsSync, JsError> {
        Ok(JsSync {
            syncer: crate::Syncer::new(serde_json::from_str(config_json).map_err(js_err)?),
        })
    }

    /// Takes a (possibly) new config; returns whether the synced state was
    /// kept (false: another source, everything is synced afresh).
    pub fn configure(&mut self, config_json: &str) -> Result<bool, JsError> {
        Ok(self
            .syncer
            .configure(serde_json::from_str(config_json).map_err(js_err)?))
    }

    /// What the state is the state of (`SyncConfig::key`): a host keys its
    /// persisted copy on it.
    pub fn key(&self) -> String {
        self.syncer.config().key.clone()
    }

    /// The state to keep across reloads (empty before anything synced).
    #[wasm_bindgen(js_name = exportState)]
    pub fn export_state(&self) -> Vec<u8> {
        self.syncer.export()
    }

    /// Resumes from `exportState` bytes; false when they do not fit.
    #[wasm_bindgen(js_name = importState)]
    pub fn import_state(&mut self, bytes: &[u8]) -> bool {
        self.syncer.import(bytes)
    }

    #[wasm_bindgen(js_name = hasView)]
    pub fn has_view(&self) -> bool {
        self.syncer.has_view()
    }

    /// The whole view as batches, for a console holding none.
    pub fn full(&self) -> js_sys::Array {
        js_bytes(self.syncer.full())
    }

    /// One sync. `emit(progressJson, batches)` is called as it goes, with
    /// `batches` an array of `Uint8Array`s (`Batch`es, maybe none). Resolves
    /// to the live txo count; rejects with the first failure, after
    /// emitting whatever was synced before it.
    pub async fn run(&mut self, live: bool, emit: js_sys::Function) -> Result<u32, JsError> {
        let mut client = floe_client::http::json::Client::connect(&self.syncer.config().floe_url)
            .await
            .map_err(js_err)?;
        let txos = self
            .syncer
            .run(
                &mut client,
                Some(Clone::clone),
                live,
                |progress, batches| {
                    let progress = serde_json::to_string(&progress).expect("infallible");
                    // A throwing callback is the host's bug; the sync goes on.
                    let _ = emit.call2(
                        &JsValue::NULL,
                        &JsValue::from_str(&progress),
                        &js_bytes(batches),
                    );
                },
            )
            .await
            .map_err(js_err)?;
        Ok(txos as u32)
    }
}

/// Which connected wallet signs, for the lineage's "can sign" marks: the
/// page tells the console (`setSigner`) when it connects one.
#[derive(Debug, Clone, Copy)]
enum Signer {
    /// A CIP-30 extension's vkh, handed in at connect time (the extension
    /// never hands over its key).
    Cip30(Hash28),
    /// The embedded key in the store (`Ctx::wallet_vkh`).
    Embedded,
}

#[wasm_bindgen]
pub struct JsConsole {
    ctx: Ctx,
    /// Never serialized, never persisted -- a fresh page load (or
    /// `new`/`load` call) always starts with an empty log, same as
    /// `ui::cli` starting a fresh `Logs` on every invocation. See
    /// `crate::logs`'s own doc.
    logs: Logs,
    /// Session-only, like the wallet itself (a `JsWallet`, which the page
    /// holds next to this console, so no wallet wait ever borrows it).
    signer: Option<Signer>,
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
            signer: None,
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
            signer: None,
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

    /// Stops tracking an in-flight tx (`Ctx::queue_forget_in_flight`).
    #[wasm_bindgen(js_name = queueForgetInFlight)]
    pub fn queue_forget_in_flight(&mut self, tx_hash_hex: &str) -> Result<bool, JsError> {
        let hash = Hash::<32>::from_str(tx_hash_hex).map_err(js_err)?;
        self.ctx.queue_forget_in_flight(hash).map_err(js_err)
    }

    #[wasm_bindgen(js_name = queueDropIntent)]
    pub fn queue_drop_intent(&mut self, tx_hash_hex: &str, index: u64) -> Result<bool, JsError> {
        self.ctx.editable().map_err(js_err)?;
        let hash = Hash::<32>::from_str(tx_hash_hex).map_err(js_err)?;
        Ok(self.ctx.queue_drop_intent(&Input::new(hash, index)))
    }

    /// Drops the queued action(s) on `channel` (an actions row's `channel`).
    #[wasm_bindgen(js_name = queueDropAction)]
    pub fn queue_drop_action(&mut self, channel: &str) -> Result<u32, JsError> {
        self.ctx.editable().map_err(js_err)?;
        Ok(self.ctx.queue_drop_action(channel) as u32)
    }

    #[wasm_bindgen(js_name = queueDropAllIntents)]
    pub fn queue_drop_all_intents(&mut self) -> Result<(), JsError> {
        self.ctx.editable().map_err(js_err)?;
        self.ctx.queue_drop_all_intents();
        Ok(())
    }

    #[wasm_bindgen(js_name = queueDropOpen)]
    pub fn queue_drop_open(&mut self, keytag: &str) -> Result<bool, JsError> {
        self.ctx.editable().map_err(js_err)?;
        Ok(self.ctx.queue_drop_open(keytag))
    }

    #[wasm_bindgen(js_name = queueDropAllOpens)]
    pub fn queue_drop_all_opens(&mut self) -> Result<(), JsError> {
        self.ctx.editable().map_err(js_err)?;
        self.ctx.queue_drop_all_opens();
        Ok(())
    }

    // --- Submit wallet ------------------------------------------------------
    //
    // The wallet is a `JsWallet` the page holds next to this console, not a
    // field of it: everything that waits on a wallet or the network borrows
    // the `JsWallet` (or nothing), never this console, so no call here can
    // meet a borrow held across an `await` (wasm-bindgen's "recursive use"
    // panic). Each wallet op is a synchronous `*Begin` here that copies out
    // what it needs, then the async `JsWallet` call. The page runs wallet
    // ops one at a time. `app.js` still does CIP-30's own
    // `enable()`/network-check/address-derivation itself and hands the `api`
    // over.

    /// A CIP-30 connection to make (`JsWallet.connect`), against this
    /// console's Floe.
    #[wasm_bindgen(js_name = connectCip30Begin)]
    pub fn connect_cip30_begin(&self, api: JsValue) -> JsConnect {
        JsConnect {
            floe_url: self.ctx.config().floe_url.clone(),
            kind: ConnectKind::Cip30(api),
        }
    }

    /// The embedded key's connection to make (`JsWallet.connect`). Fails if
    /// no key is configured. The key stays inside the engine.
    #[wasm_bindgen(js_name = connectEmbeddedBegin)]
    pub fn connect_embedded_begin(&self) -> Result<JsConnect, JsError> {
        Ok(JsConnect {
            floe_url: self.ctx.config().floe_url.clone(),
            kind: ConnectKind::Embedded {
                store: self.ctx.wallet_export(),
                network: self.ctx.config().network_id().map_err(js_err)?,
            },
        })
    }

    /// Which connected wallet signs (`"cip30"` with the vkh
    /// `decodeAddressVkh` gave, or `"embedded"`), for the channel rows'
    /// "can sign" marks; `clearSigner` when it is disconnected.
    #[wasm_bindgen(js_name = setSigner)]
    pub fn set_signer(&mut self, backend: &str, vkh_hex: Option<String>) -> Result<(), JsError> {
        self.signer = Some(match backend {
            "embedded" => Signer::Embedded,
            "cip30" => {
                let hex = vkh_hex.ok_or_else(|| js_err("cip30 signer needs its vkh"))?;
                Signer::Cip30(Hash28::from(<[u8; 28]>::from(
                    Hash::<28>::from_str(&hex).map_err(js_err)?,
                )))
            }
            other => return Err(js_err(format!("unknown wallet backend {other:?}"))),
        });
        Ok(())
    }

    #[wasm_bindgen(js_name = clearSigner)]
    pub fn clear_signer(&mut self) {
        self.signer = None;
    }

    /// `channels_lineage`'s `active_signer`: the connected wallet's vkh.
    fn active_signer_vkh(&self) -> Option<Hash28> {
        match self.signer? {
            Signer::Cip30(vkh) => Some(vkh),
            Signer::Embedded => self.ctx.wallet_vkh(),
        }
    }

    /// A plain payment to make (`JsWallet.sendPayment`); `amount` as typed (`5 ₳`).
    #[wasm_bindgen(js_name = paymentBegin)]
    pub fn payment_begin(&self, address: &str, amount: &str) -> Result<JsTxPlan, JsError> {
        self.plan(Some(address), amount)
    }

    /// A sweep to make (`JsWallet.sweep`): everything but `margin` to `address`.
    #[wasm_bindgen(js_name = sweepBegin)]
    pub fn sweep_begin(&self, address: &str, margin: &str) -> Result<JsTxPlan, JsError> {
        self.plan(Some(address), margin)
    }

    /// A reference-script upload (at `address`, else the wallet's own) or
    /// teardown to make (`JsWallet.uploadReferenceScript`/`teardownReferenceScript`).
    #[wasm_bindgen(js_name = referenceBegin)]
    pub fn reference_begin(&self, address: Option<String>) -> Result<JsTxPlan, JsError> {
        self.plan(address.as_deref(), "0")
    }

    fn plan(&self, address: Option<&str>, lovelace: &str) -> Result<JsTxPlan, JsError> {
        Ok(JsTxPlan {
            network: self.ctx.config().network.clone(),
            to: address.map(parse_address).transpose()?,
            lovelace: self
                .ctx
                .parse_amount(&subbit_core::Asset::Lovelace, lovelace)
                .map_err(js_err)?,
        })
    }

    /// Starts a submit (`Ctx::submit_begin`): the job carries a working copy
    /// of what a submit needs; `JsWallet.submit(job)` runs it and
    /// `submitFinish(job)` folds it back. Queue edits are refused meanwhile.
    #[wasm_bindgen(js_name = submitBegin)]
    pub fn submit_begin(&mut self) -> Result<JsSubmit, JsError> {
        Ok(JsSubmit {
            work: self.ctx.submit_begin().map_err(js_err)?,
            result: None,
        })
    }

    /// Ends a submit, always (even after a failure): returns the tx hash,
    /// or throws what failed.
    #[wasm_bindgen(js_name = submitFinish)]
    pub fn submit_finish(&mut self, job: JsSubmit) -> Result<String, JsError> {
        self.ctx.submit_finish(job.work);
        match job.result {
            Some(Ok(hash)) => Ok(hash),
            Some(Err(e)) => Err(js_err(e)),
            None => Err(js_err("submit was never run")),
        }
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

    #[wasm_bindgen(js_name = configSetIndex)]
    pub fn config_set_index(&mut self, url: &str) {
        self.ctx.config_set_index(url.to_string());
    }

    #[wasm_bindgen(js_name = configSetProviderMode)]
    pub fn config_set_provider_mode(&mut self, on: bool) {
        self.ctx.config_set_provider_mode(on);
    }

    /// The global default for showing tags (`configJson().tags_as_text`):
    /// text, best effort (`true`), or exact hex.
    #[wasm_bindgen(js_name = configSetTagsAsText)]
    pub fn config_set_tags_as_text(&mut self, on: bool) {
        self.ctx.config_set_tags_as_text(on);
    }

    /// Every display setting at once (`configJson().display`, a
    /// `config::Display`): tags, precision, notation, time style, grouping.
    #[wasm_bindgen(js_name = configSetDisplayJson)]
    pub fn config_set_display_json(&mut self, json: &str) -> Result<(), JsError> {
        self.ctx
            .config_set_display(serde_json::from_str(json).map_err(js_err)?);
        Ok(())
    }

    /// CIP-30 `getNetworkId()` against the configured network.
    #[wasm_bindgen(js_name = walletNetworkOk)]
    pub fn wallet_network_ok(&self, cip30_network_id: u8) -> bool {
        self.ctx.config().matches_wallet_network(cip30_network_id)
    }

    // --- Lineage sync -------------------------------------------------------
    //
    // The sync runs elsewhere (a `JsSync`, in a Web Worker); this console
    // only merges what it sends, in short synchronous calls, and is never
    // waited on for it.

    /// What the sync service needs (`Ctx::sync_config`), as JSON for
    /// `new JsSync(...)`/`configure`.
    #[wasm_bindgen(js_name = syncConfigJson)]
    pub fn sync_config_json(&self) -> String {
        serde_json::to_string(&self.ctx.sync_config()).expect("infallible")
    }

    /// Folds in one batch from the sync service (`Ctx::sync_merge`); false
    /// when it was for another setup and was ignored.
    #[wasm_bindgen(js_name = syncMerge)]
    pub fn sync_merge(&mut self, bytes: &[u8]) -> Result<bool, JsError> {
        self.ctx.sync_merge(bytes).map_err(js_err)
    }

    /// Derives up to `max` keyring keys ahead of need (`Ctx::warm_keys`); true
    /// once all are. For idle time, so no render pays for them all at once.
    #[wasm_bindgen(js_name = warmKeys)]
    pub fn warm_keys(&self, max: u32) -> bool {
        self.ctx.warm_keys(max as usize)
    }

    /// Whether there is a view to show yet.
    #[wasm_bindgen(js_name = syncHasView)]
    pub fn sync_has_view(&self) -> bool {
        self.ctx.sync_has_view()
    }

    /// One page of channel rows with the table's counts
    /// (`LineageView::page`); `query_json` is a `RowsQuery`.
    #[wasm_bindgen(js_name = channelRowsPageJson)]
    pub fn channel_rows_page_json(
        &self,
        default_confirmation_depth: u32,
        query_json: &str,
    ) -> Result<String, JsError> {
        let query: crate::RowsQuery = serde_json::from_str(query_json).map_err(js_err)?;
        let view = self
            .ctx
            .lineage(default_confirmation_depth, self.active_signer_vkh())
            .map_err(js_err)?;
        serde_json::to_string(&view.page(&query)).map_err(js_err)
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

    /// One channel in full (`Ctx::channel_detail`): `id` is a row's `id`.
    #[wasm_bindgen(js_name = channelDetailJson)]
    pub fn channel_detail_json(
        &self,
        id: &str,
        default_confirmation_depth: u32,
        tz_offset_min: i32,
        display_json: Option<String>,
    ) -> Result<String, JsError> {
        let detail = self
            .ctx
            .channel_detail(
                id,
                default_confirmation_depth,
                self.active_signer_vkh(),
                tz_offset_min,
                display_json.as_deref(),
            )
            .map_err(js_err)?;
        serde_json::to_string(&detail).map_err(js_err)
    }

    /// The channels with this keytag, as rows (`Ctx::channels_with_keytag`).
    #[wasm_bindgen(js_name = channelsWithKeytagJson)]
    pub fn channels_with_keytag_json(
        &self,
        keytag: &str,
        default_confirmation_depth: u32,
    ) -> Result<String, JsError> {
        let rows = self
            .ctx
            .channels_with_keytag(keytag, default_confirmation_depth, self.active_signer_vkh())
            .map_err(js_err)?;
        serde_json::to_string(&rows).map_err(js_err)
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

    /// Saves a provider from its terms as `fetchProviderTerms` returned
    /// them (`Ctx::providers_ingest`). The fetch borrows no console.
    #[wasm_bindgen(js_name = providersIngest)]
    pub fn providers_ingest(
        &mut self,
        label: &str,
        base_url: &str,
        body: &str,
    ) -> Result<(), JsError> {
        let now = (js_sys::Date::now() / 1000.0) as u64;
        self.ctx
            .providers_ingest(label.to_string(), base_url.to_string(), body, now)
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

    /// Show a channel's tag as text (`true`) or hex; choosing the global
    /// default clears the channel's override.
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

/// GET of a provider's well-known terms, as text for
/// `JsConsole.providersIngest`. Borrows no console.
#[wasm_bindgen(js_name = fetchProviderTerms)]
pub async fn fetch_provider_terms(base_url: String) -> Result<String, JsError> {
    let response = gloo_net::http::Request::get(&Ctx::providers_terms_url(&base_url))
        .send()
        .await
        .map_err(js_err)?;
    if !response.ok() {
        return Err(js_err(format!("http {}", response.status())));
    }
    response.text().await.map_err(js_err)
}

enum ConnectKind {
    Cip30(JsValue),
    Embedded {
        store: subbit_wallet::Store,
        network: NetworkId,
    },
}

/// A wallet connection to make (`JsConsole.connect*Begin`): owns what it
/// needs, so connecting borrows no console.
#[wasm_bindgen]
pub struct JsConnect {
    floe_url: String,
    kind: ConnectKind,
}

/// What one plain wallet tx needs, copied out of the console
/// (`JsConsole.paymentBegin`/`sweepBegin`/`referenceBegin`).
#[wasm_bindgen]
pub struct JsTxPlan {
    network: String,
    to: Option<Address<kind::Any>>,
    lovelace: u64,
}

/// One submit (`JsConsole.submitBegin`): a working copy of the console's
/// state, run by `JsWallet.submit` and folded back by
/// `JsConsole.submitFinish`.
#[wasm_bindgen]
pub struct JsSubmit {
    work: Ctx,
    result: Option<Result<String, String>>,
}

/// This session's submit wallet, whichever backend, wrapped in a `Mule` so
/// every submission is tracked to its resolution. Held by the page next to
/// its `JsConsole`, never inside it: a wallet op waits on the wallet and the
/// network for as long as it takes, and only ever borrows this. The page
/// runs one wallet op at a time.
#[wasm_bindgen]
pub struct JsWallet {
    mule: ConsoleMule,
}

fn need_to(plan: &JsTxPlan) -> Result<Address<kind::Any>, JsError> {
    plan.to.clone().ok_or_else(|| js_err("no address given"))
}

#[wasm_bindgen]
impl JsWallet {
    /// Connects (`JsConsole.connectCip30Begin`/`connectEmbeddedBegin`).
    pub async fn connect(connect: JsConnect) -> Result<JsWallet, JsError> {
        let floe = || async {
            floe_client::http::json::Client::connect(&connect.floe_url)
                .await
                .map_err(js_err)
        };
        let handle = match &connect.kind {
            ConnectKind::Cip30(api) => WalletHandle::Cip30(cip30::Cip30::new(api.clone())),
            ConnectKind::Embedded { store, network } => WalletHandle::Embedded(
                subbit_wallet::Embedded::from_store(store, floe().await?, *network)
                    .map_err(js_err)?,
            ),
        };
        Ok(JsWallet {
            mule: Mule::new(
                handle,
                floe().await?,
                Policy::DEFAULT,
                crate::sleep::clock(),
            ),
        })
    }

    /// `"cip30"` or `"embedded"`.
    pub fn backend(&self) -> String {
        match self.mule.wallet() {
            WalletHandle::Cip30(_) => "cip30",
            WalletHandle::Embedded(_) => "embedded",
        }
        .to_string()
    }

    /// What the wallet holds, for display: address, lovelace, utxo count and
    /// number of distinct native assets. Same for both backends.
    #[wasm_bindgen(js_name = infoJson)]
    pub async fn info_json(&mut self) -> Result<String, JsError> {
        let backend = self.backend();
        let address = self
            .mule
            .change_address()
            .await
            .map_err(js_err)?
            .to_string();
        let utxos = self
            .mule
            .utxos(None)
            .await
            .map_err(js_err)?
            .unwrap_or_default();
        let lovelace: u64 = utxos.values().map(|o| o.value().lovelace()).sum();
        let assets: usize = utxos
            .values()
            .flat_map(|o| o.value().assets().values().map(|m| m.len()))
            .sum();
        Ok(serde_json::json!({
            "backend": backend,
            "address": address,
            "lovelace": lovelace,
            "utxos": utxos.len(),
            "assets": assets,
        })
        .to_string())
    }

    /// A plain payment (`JsConsole.paymentBegin`); returns the tx hash.
    #[wasm_bindgen(js_name = sendPayment)]
    pub async fn send_payment(&mut self, plan: JsTxPlan) -> Result<String, JsError> {
        let to = need_to(&plan)?;
        let hash = crate::send_payment(&mut self.mule, &plan.network, to, plan.lovelace)
            .await
            .map_err(js_err)?;
        Ok(hash.to_string())
    }

    /// Everything but the plan's amount (`JsConsole.sweepBegin`), in as many
    /// txs as it takes; returns how many.
    pub async fn sweep(&mut self, plan: JsTxPlan) -> Result<u32, JsError> {
        let to = need_to(&plan)?;
        let txs = crate::sweep(&mut self.mule, &plan.network, to, 30, plan.lovelace)
            .await
            .map_err(js_err)?;
        Ok(txs as u32)
    }

    /// `JsConsole.referenceBegin`: at its address, else the wallet's own.
    #[wasm_bindgen(js_name = uploadReferenceScript)]
    pub async fn upload_reference_script(&mut self, plan: JsTxPlan) -> Result<String, JsError> {
        let hash = crate::upload_reference_script(&mut self.mule, &plan.network, plan.to)
            .await
            .map_err(js_err)?;
        Ok(hash.to_string())
    }

    #[wasm_bindgen(js_name = teardownReferenceScript)]
    pub async fn teardown_reference_script(&mut self, plan: JsTxPlan) -> Result<String, JsError> {
        let hash = crate::teardown_reference_script(&mut self.mule, &plan.network)
            .await
            .map_err(js_err)?;
        Ok(hash.to_string())
    }

    /// Runs a submit job (`JsConsole.submitBegin`): refresh, reference
    /// script, build, sign, submit, wait for landing
    /// (`submit::sync_and_submit`), on the job's own copy. Never throws:
    /// hand the job back to `JsConsole.submitFinish`, which reports.
    pub async fn submit(&mut self, mut job: JsSubmit) -> JsSubmit {
        let result = match floe_client::http::json::Client::connect(&job.work.config().floe_url)
            .await
        {
            Ok(mut client) => {
                let clock = self.mule.clock().clone();
                crate::sync_and_submit(self.mule.wallet_mut(), &mut client, &clock, &mut job.work)
                    .await
                    .map(|h| h.to_string())
                    .map_err(|e| e.to_string())
            }
            Err(e) => Err(e.to_string()),
        };
        job.result = Some(result);
        job
    }
}
