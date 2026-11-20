//! Prints the `SearchUtxosResponse` JSON the browser e2e test's mock Floe
//! serves (`packages/app/test/fixtures/search_utxos.json`): one live, final `Opened`
//! channel at the subbit validator, owned by the key with seed `[7; 32]`
//! (the e2e adds that same key, so the channel is "mine" and signable).
//!
//!   cargo run -q -p subbit-console --example mock_floe_fixture \
//!     > packages/app/test/fixtures/search_utxos.json

use floe_dto_http::cardano::{Datum, TxOutput};
use floe_dto_http::query::{Address, ChainPoint, SearchUtxosResponse, TxoRef, Utxo};
use subbit_console::SigningKeyHex;
use subbit_core::{Asset, Duration, Hash28, Tag};
use subbit_l1_dto::{Constants, Stage};
use subbit_tx::{Channel, Variables};

fn main() {
    let key = SigningKeyHex::from_seed([7u8; 32]);
    let constants = Constants::new(
        Tag::from(b"e2e-tag".to_vec()),
        Asset::Lovelace,
        key.verifying_key(),
        key.consumer_hash(),
        Hash28::from([2u8; 28]),
        Duration::from_secs(900),
    );
    let channel = Channel::new(
        constants,
        Variables::new(5_000_000, Stage::Opened { subbed: 0 }),
    );

    let address = subbit_tx::validator::address(
        cardano_sdk::NetworkId::from(cardano_sdk::Network::Preprod),
        None,
    );
    let datum = minicbor::to_vec(channel.datum()).expect("encode datum");
    let utxo = Utxo {
        txo_ref: TxoRef {
            hash: [0xab; 32],
            index: 0,
        },
        output: TxOutput {
            address: Address(address.to_string().parse().expect("bech32 address")),
            coin: channel.buffered_value().lovelace(),
            assets: vec![],
            datum: Some(Datum {
                hash: [0xcd; 32],
                original_cbor: Some(datum),
            }),
            script: None,
        },
        block_ref: ChainPoint {
            slot: 1_000,
            hash: vec![0x11; 32],
            height: 100,
            timestamp: 1_700_000_000_000,
        },
        spent_by: None,
    };
    let response = SearchUtxosResponse {
        items: vec![utxo],
        ledger_tip: ChainPoint {
            slot: 2_000,
            hash: vec![0x22; 32],
            height: 200,
            timestamp: 1_700_001_000_000,
        },
        next_token: None,
    };
    println!("{}", serde_json::to_string_pretty(&response).expect("json"));
}
