//! Test doubles for code that holds a [`Mule`](crate::Mule): a scripted
//! Floe `Backend` that knows which utxos were spent, and by whom.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use cardano_sdk::{Hash, Input};
use floe_client::Backend;
use floe_dto_http::health::{HealthResponse, MetricsResponse};
use floe_dto_http::query::{
    ChainPoint, ReadDataRequest, ReadDataResponse, ReadTxRequest, ReadTxResponse, ReadUtxosRequest,
    ReadUtxosResponse, SearchUtxosRequest, SearchUtxosResponse, Utxo,
};
use floe_dto_http::submit::SubmitTxResponse;

/// Answers `ReadUtxos` from a shared record of spends: a recorded input is
/// spent by the recorded tx, any other is live. Clones share the record, so a
/// test (or a fake wallet) records spends through one clone while a `Mule`
/// reads through another.
#[derive(Clone, Default)]
pub struct Spent(Arc<Mutex<BTreeMap<Input, Hash<32>>>>);

impl Spent {
    pub fn spend(&self, input: Input, by: Hash<32>) {
        self.0.lock().unwrap().insert(input, by);
    }

    pub fn spend_all(&self, inputs: impl IntoIterator<Item = Input>, by: Hash<32>) {
        let mut m = self.0.lock().unwrap();
        for i in inputs {
            m.insert(i, by);
        }
    }
}

const ADDRESS: &str = "addr1qxu84ftxpzh3zd8p9awp2ytwzk5exj0fxcj7paur4kd4ytun36yuhgl049rxhhuckm2lpq3rmz5dcraddyl45d6xgvqqsp504c";

impl Backend for Spent {
    async fn read_utxos(
        &mut self,
        req: ReadUtxosRequest,
    ) -> floe_client::Result<ReadUtxosResponse> {
        let spent = self.0.lock().unwrap();
        let items = req
            .keys
            .into_iter()
            .map(|txo_ref| {
                let spent_by = spent
                    .get(&subbit_floe::to_input(&txo_ref))
                    .map(|h| <[u8; 32]>::from(*h));
                Utxo {
                    txo_ref,
                    output: floe_dto_http::cardano::TxOutput {
                        address: floe_dto_http::query::Address(ADDRESS.parse().unwrap()),
                        coin: 0,
                        assets: vec![],
                        datum: None,
                        script: None,
                    },
                    block_ref: ChainPoint::default(),
                    spent_by,
                }
            })
            .collect();
        Ok(ReadUtxosResponse {
            items,
            ledger_tip: ChainPoint::default(),
        })
    }
    async fn search_utxos(
        &mut self,
        _: SearchUtxosRequest,
    ) -> floe_client::Result<SearchUtxosResponse, floe_client::search_utxos::Error> {
        unimplemented!("testing::Spent only answers read_utxos")
    }
    async fn read_data(
        &mut self,
        _: ReadDataRequest,
    ) -> floe_client::Result<Option<ReadDataResponse>> {
        unimplemented!()
    }
    async fn read_tx(&mut self, _: ReadTxRequest) -> floe_client::Result<Option<ReadTxResponse>> {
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
