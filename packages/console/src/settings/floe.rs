//! Floe I/O glue, generic over `floe_client::Backend` -- never tied to
//! a transport, so `floe_client::http::json::Client` (wasm, via
//! `"http-json"`'s wasm32 `gloo-net` substitute) and any future native
//! transport (same `Client`, via `reqwest`) both just work.
//!
//! Just `discover_live`: every live txo at each whitelisted validator
//! (plan section K). It backs the queue's live-txo cache and submit's
//! reference-script lookup. Channel lineage is not built here: it is
//! computed by `Ctx::refresh_lineage` (from `subbit-index`, or from Floe directly).

use std::collections::BTreeSet;

use cardano_sdk::Hash;
use floe_client::Backend;
use floe_dto_http::query::Utxo;

/// Where the queue's reference script came from.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub enum ReferenceSource {
    /// A provider's published one (preferred), by label.
    Provider(String),
    /// One a wallet of ours holds on-chain.
    SelfHosted,
}

/// Every live TxO at any whitelisted validator's payment credential
/// (any stake credential). A Floe-side error for any validator aborts
/// the fetch.
pub async fn discover_live(
    backend: &mut impl Backend,
    validators: &BTreeSet<Hash<28>>,
) -> floe_client::Result<Vec<Utxo>> {
    let mut items = Vec::new();
    for validator in validators {
        let pay_hash: [u8; 28] = (*validator).into();
        items.extend(subbit_floe::search_live(backend, pay_hash, None).await?);
    }
    Ok(items)
}

#[cfg(test)]
mod tests {
    use super::*;
    use floe_dto_http::health::{HealthResponse, MetricsResponse};
    use floe_dto_http::query::ChainPoint;
    use floe_dto_http::query::{
        ReadDataRequest, ReadDataResponse, ReadTxRequest, ReadTxResponse, ReadUtxosRequest,
        ReadUtxosResponse, SearchUtxosRequest, SearchUtxosResponse, TxoRef,
    };
    use floe_dto_http::submit::SubmitTxResponse;

    /// Canned per-`pay_hash` responses, one page each -- enough to
    /// exercise multi-validator merging without a real server.
    struct MockBackend(std::collections::BTreeMap<[u8; 28], SearchUtxosResponse>);

    impl Backend for MockBackend {
        async fn read_utxos(
            &mut self,
            _: ReadUtxosRequest,
        ) -> floe_client::Result<ReadUtxosResponse> {
            unimplemented!()
        }
        async fn search_utxos(
            &mut self,
            req: SearchUtxosRequest,
        ) -> floe_client::Result<SearchUtxosResponse, floe_client::search_utxos::Error> {
            Ok(self
                .0
                .get(&req.pay_hash.unwrap())
                .cloned()
                .unwrap_or(SearchUtxosResponse {
                    items: vec![],
                    ledger_tip: ChainPoint::default(),
                    next_token: None,
                }))
        }
        async fn read_data(
            &mut self,
            _: ReadDataRequest,
        ) -> floe_client::Result<Option<ReadDataResponse>> {
            unimplemented!()
        }
        async fn read_tx(
            &mut self,
            _: ReadTxRequest,
        ) -> floe_client::Result<Option<ReadTxResponse>> {
            unimplemented!()
        }
        async fn submit_tx(
            &mut self,
            _: Vec<u8>,
        ) -> floe_client::Result<SubmitTxResponse, floe_client::submit_tx::Error> {
            unimplemented!()
        }
        async fn get_health(&mut self) -> floe_client::Result<HealthResponse> {
            unimplemented!()
        }
        async fn get_metrics(&mut self) -> floe_client::Result<MetricsResponse> {
            unimplemented!()
        }
    }

    fn utxo(index: u16) -> Utxo {
        Utxo {
            txo_ref: TxoRef { hash: [0u8; 32], index },
            output: floe_dto_http::cardano::TxOutput {
                address: floe_dto_http::query::Address(
                    "addr1qxu84ftxpzh3zd8p9awp2ytwzk5exj0fxcj7paur4kd4ytun36yuhgl049rxhhuckm2lpq3rmz5dcraddyl45d6xgvqqsp504c"
                        .parse()
                        .unwrap(),
                ),
                coin: 0,
                assets: vec![],
                datum: None,
                script: None,
            },
            block_ref: ChainPoint::default(),
            spent_by: None,
        }
    }

    #[tokio::test]
    async fn merges_live_across_validators() {
        let v1 = Hash::<28>::from([1u8; 28]);
        let v2 = Hash::<28>::from([2u8; 28]);
        let mut backend = MockBackend(std::collections::BTreeMap::from([
            (
                <[u8; 28]>::from(v1),
                SearchUtxosResponse {
                    items: vec![utxo(0)],
                    ledger_tip: ChainPoint {
                        height: 10,
                        ..Default::default()
                    },
                    next_token: None,
                },
            ),
            (
                <[u8; 28]>::from(v2),
                SearchUtxosResponse {
                    items: vec![utxo(1)],
                    ledger_tip: ChainPoint {
                        height: 20,
                        ..Default::default()
                    },
                    next_token: None,
                },
            ),
        ]));

        let items = discover_live(&mut backend, &BTreeSet::from([v1, v2]))
            .await
            .unwrap();
        assert_eq!(items.len(), 2);
    }
}
