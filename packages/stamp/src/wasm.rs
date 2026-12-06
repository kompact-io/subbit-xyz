use wasm_bindgen::prelude::*;

use crate::{
    Id, Stamp,
    catalog::{self, Charge},
    dialect::vanilla,
};

#[wasm_bindgen]
pub struct JsStamp(Stamp);

#[wasm_bindgen]
impl JsStamp {
    /// `signing_key`: 32 raw ed25519 seed bytes. `ttl_relative_secs`: Pop TTL.
    #[wasm_bindgen(constructor)]
    pub fn new(signing_key: &[u8], tag: &[u8], ttl_relative_secs: u64) -> Result<JsStamp, JsError> {
        let key: [u8; 32] = signing_key
            .try_into()
            .map_err(|_| JsError::new("signing_key must be 32 bytes"))?;
        let key = ed25519_dalek::SigningKey::from_bytes(&key);
        let tag = subbit_core::Tag::from(tag.to_vec());
        let id = Id::new(key, tag);
        let ttl = subbit_core::Duration::from_secs(ttl_relative_secs);
        Ok(JsStamp(Stamp::new(id, ttl)))
    }

    /// `setup`: a `StampSetup` line, as the console's "Copy stamp setup" gives.
    #[wasm_bindgen(js_name = fromSetup)]
    pub fn from_setup(setup: &str, ttl_relative_secs: u64) -> Result<JsStamp, JsError> {
        let setup: crate::StampSetup = setup.parse().map_err(|e| JsError::new(&format!("{e}")))?;
        let ttl = subbit_core::Duration::from_secs(ttl_relative_secs);
        Ok(JsStamp(Stamp::new(setup.into(), ttl)))
    }

    /// Base64 request envelope; send it yourself, then pass the reply to `response`.
    #[wasm_bindgen(js_name = spend)]
    pub fn spend(&mut self, cost: u64) -> String {
        vanilla::request(&mut self.0, cost)
    }

    #[wasm_bindgen(js_name = response)]
    pub fn response(&mut self, envelope: &str) -> Result<(), JsError> {
        vanilla::response(&mut self.0, envelope).map_err(|e| JsError::new(&e.to_string()))
    }

    /// A failed reply: raw CBOR body plus HTTP status. A gate refusal carries the
    /// channel status, so a page that is behind (fresh load, another tab) resyncs and
    /// can retry. Always throws, unless the reply turns out to be a success.
    #[wasm_bindgen(js_name = failure)]
    pub fn failure(&mut self, status: u16, bytes: &[u8]) -> Result<(), JsError> {
        vanilla::response_failure(&mut self.0, status, bytes)
            .map_err(|e| JsError::new(&e.to_string()))
    }

    #[wasm_bindgen(js_name = balance)]
    pub fn committed(&self) -> u64 {
        self.0.committed().unwrap_or(0)
    }

    /// `catalog_json`: a JSON `Catalog`, e.g. from `.well-known/subbit`.
    #[wasm_bindgen(js_name = setCatalog)]
    pub fn set_catalog(&mut self, catalog_json: &str) -> Result<(), JsError> {
        let catalog: subbit_l2_dto::Catalog =
            serde_json::from_str(catalog_json).map_err(|e| JsError::new(&e.to_string()))?;
        self.0
            .set_catalog(catalog)
            .map_err(|e| JsError::new(&e.to_string()))
    }

    /// The cached catalog's quote for `path`, matched as the gate does; `None` when out of
    /// catalog.
    #[wasm_bindgen(js_name = quote)]
    pub fn quote(&mut self, path: &str) -> Result<Option<u64>, JsError> {
        match self.0.resolve_charge(path, &catalog::reject) {
            Ok(Charge::Priced(cost)) => Ok(Some(cost)),
            Ok(Charge::Reject | Charge::Unpriced) => Ok(None),
            Err(e) => Err(JsError::new(&e.to_string())),
        }
    }

    /// JSON, for the JS side to present for consent.
    #[wasm_bindgen(js_name = catalog)]
    pub fn catalog(&self) -> Option<String> {
        self.0
            .catalog()
            .map(|c| serde_json::to_string(c).expect("Catalog serialization is infallible"))
    }
}
