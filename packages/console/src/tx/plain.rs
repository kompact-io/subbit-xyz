//! Plain, queue-free transactions a single wallet can build and submit
//! on its own: `upload_reference_script` (needed before staging a
//! `Want` against an existing channel) and `send_payment`.

use std::collections::BTreeMap;

use cardano_sdk::{
    ChangeStrategy, Hash, Input, Output, Transaction, address::kind,
    transaction::state::ReadyForSigning,
};
use subbit_tx::{NetworkParameters, VALIDATOR};
#[cfg(test)]
use subbit_wallet::Policy;
use subbit_wallet::{Mule, Resolution, Wallet};

use crate::Error;

/// Lovelace kept on top of a plain tx's outputs when choosing inputs: its fee plus a change
/// output above minUTxO.
const PLAIN_FEE_MARGIN: u64 = 5_000_000;

/// Reference-script outputs can't be spent as ordinary fuel -- same
/// filter `cardano-wallet`'s own `txs::scriptless` applied.
fn scriptless(utxos: &BTreeMap<Input, Output>) -> BTreeMap<Input, Output> {
    utxos
        .iter()
        .filter(|(_, o)| o.script().is_none())
        .map(|(i, o)| (i.clone(), o.clone()))
        .collect()
}

/// Shared build -> sign -> submit plumbing for `upload_reference_script`,
/// `send_payment`, and `sweep` -- all three are a single-wallet, no-`Ctx`-
/// involved plain tx (no consumer/provider witnesses to aggregate, unlike
/// `submit`), so none needs `submit`'s own multi-signatory logic. Takes
/// `sender_utxos` explicitly rather than always querying `wallet.utxos(None)`
/// itself -- `sweep`'s own batching needs to build against one chunk of a
/// larger utxo set at a time, not everything the wallet holds.
#[tracing::instrument(skip(wallet, sender_utxos, outputs), ret(Debug), err(Debug))]
async fn build_sign_submit_with<W: Wallet>(
    wallet: &mut W,
    network: &str,
    sender_utxos: &BTreeMap<Input, Output>,
    change_address: cardano_sdk::Address<kind::Any>,
    outputs: Vec<Output>,
) -> Result<Hash<32>, Error> {
    let network_parameters =
        NetworkParameters::for_network(network).map_err(|e| Error::Network(e.to_string()))?;

    let inputs = sender_utxos.keys().map(|input| (input.clone(), None));
    let mut tx: Transaction<ReadyForSigning> = Transaction::build(
        &network_parameters.protocol_parameters,
        sender_utxos,
        |tx| {
            tx.with_inputs(inputs.to_owned())
                .with_outputs(outputs.to_owned())
                .with_change_strategy(ChangeStrategy::as_last_output(change_address.to_owned()))
                .ok()
        },
    )
    .map_err(|e| Error::Queue(e.to_string()))?;

    let (vkey, sig) = wallet
        .sign_tx(&tx)
        .await
        .map_err(|e| Error::Wallet(e.to_string()))?;
    tx.add_witness(vkey, sig);
    wallet
        .submit(&tx)
        .await
        .map_err(|e| Error::Wallet(e.to_string()))
}

async fn build_sign_submit<W: Wallet>(
    wallet: &mut W,
    network: &str,
    outputs: Vec<Output>,
) -> Result<Hash<32>, Error> {
    let change_address: cardano_sdk::Address<kind::Any> = wallet
        .change_address()
        .await
        .map_err(|e| Error::Wallet(e.to_string()))?;
    let utxos = wallet
        .utxos(None)
        .await
        .map_err(|e| Error::Wallet(e.to_string()))?
        .ok_or_else(|| Error::Wallet("wallet reported no coverable utxos".to_string()))?;
    // Only the inputs the outputs need, not the whole wallet: spending every utxo here would
    // consolidate it into one change output, so a following back-to-back batch (see
    // `submit::drain`, which can't see an in-flight tx's unconfirmed change) would find no
    // fuel left.
    let need = outputs.iter().map(|o| o.value().lovelace()).sum::<u64>() + PLAIN_FEE_MARGIN;
    let scriptless = scriptless(&utxos);
    let picked = subbit_tx::fuel::select(&scriptless, &cardano_sdk::Value::new(need))
        .map_err(|e| Error::Queue(e.to_string()))?;
    let sender_utxos: BTreeMap<Input, Output> = picked
        .into_iter()
        .filter_map(|i| scriptless.get(&i).map(|o| (i, o.clone())))
        .collect();
    build_sign_submit_with(wallet, network, &sender_utxos, change_address, outputs).await
}

/// A swept-output value below this is rejected by `Transaction::build` as under the real
/// protocol minUTxO (a plain lovelace-only output needs ~978_370 on preprod/mainnet as
/// measured live) -- kept comfortably above that rather than exact, same spirit as
/// `subbit_tx::queue`'s own size margins. Below this, there's nothing left worth sweeping.
const MIN_SWEEP_OUTPUT: u64 = 1_500_000;

/// Sweeps every scriptless utxo `wallet` holds to `target`, batching across as many
/// transactions as it takes (`max_inputs_per_tx` at a time) -- a wallet that's accumulated
/// far more utxos than fit in one tx (e.g. `subbit-claim`'s own change output, repeated
/// across many Sub/Settle batches over a long-running deployment) can still be fully
/// reclaimed, rather than `send_payment`'s single unbounded attempt blowing the tx size
/// budget outright. Waits for each batch to land before re-querying the wallet's utxos for
/// the next one, so a not-yet-confirmed spend is never mistaken for still-live and double-
/// spent into the next batch. `margin` is subtracted from each batch's own swept total as a
/// safety buffer, purely to decide (via `MIN_SWEEP_OUTPUT`) whether a batch is worth
/// building at all -- not used to size the real output. There's no explicit output: the
/// whole chunk's value (minus the real, measured fee) becomes the tx's *only* output, via
/// `ChangeStrategy::as_last_output(target)` -- an explicit `Output` alongside that change
/// strategy would split the sweep into two outputs at the same address, and whichever one
/// absorbed the fee's own slack would land under minUTxO on its own regardless of which
/// address it went to. How long each batch is waited for is the `Mule`'s own `Policy`.
/// `margin` lovelace (minus the tx's own fee) is left behind at `wallet`'s own change
/// address rather than swept to `target` -- `target` gets an explicit `balance - margin`
/// output instead of absorbing the whole chunk via `ChangeStrategy`, and the wallet's own
/// change address absorbs the fee out of what's left behind. Returns the number of sweep
/// transactions it took.
pub async fn sweep<W: Wallet, B: floe_client::Backend>(
    wallet: &mut Mule<W, B>,
    network: &str,
    target: cardano_sdk::Address<kind::Any>,
    max_inputs_per_tx: usize,
    margin: u64,
) -> Result<usize, Error> {
    let mut batches = 0usize;
    loop {
        let utxos = wallet
            .utxos(None)
            .await
            .map_err(|e| Error::Wallet(e.to_string()))?
            .ok_or_else(|| Error::Wallet("wallet reported no coverable utxos".to_string()))?;
        let scriptless_utxos = scriptless(&utxos);
        if scriptless_utxos.is_empty() {
            break;
        }

        let chunk: BTreeMap<Input, Output> = scriptless_utxos
            .into_iter()
            .take(max_inputs_per_tx)
            .collect();
        let balance: u64 = chunk.values().map(|o| o.value().lovelace()).sum();
        if balance <= margin || balance - margin < MIN_SWEEP_OUTPUT {
            break;
        }

        let own_change_address = wallet
            .change_address()
            .await
            .map_err(|e| Error::Wallet(e.to_string()))?;
        let swept = Output::new(target.clone(), cardano_sdk::Value::new(balance - margin));
        let hash = build_sign_submit_with(wallet, network, &chunk, own_change_address, vec![swept])
            .await?;
        match wallet.await_resolved(&[hash]).await.as_slice() {
            [(_, Resolution::Landed)] => {}
            other => {
                return Err(Error::Wallet(format!(
                    "sweep tx {hash} did not land: {other:?}"
                )));
            }
        }
        batches += 1;
    }
    Ok(batches)
}

/// Uploads the subbit validator as a reference script, at `address`
/// if given, else `wallet`'s own change address -- the common case,
/// a wallet hosting a reference script for its own future use.
pub async fn upload_reference_script<W: Wallet>(
    wallet: &mut W,
    network: &str,
    address: Option<cardano_sdk::Address<kind::Any>>,
) -> Result<Hash<32>, Error> {
    let address = match address {
        Some(address) => address,
        None => wallet
            .change_address()
            .await
            .map_err(|e| Error::Wallet(e.to_string()))?,
    };
    let output = Output::to(address).with_plutus_script(VALIDATOR.script.clone());
    build_sign_submit(wallet, network, vec![output]).await
}

/// `upload_reference_script`'s reverse: reclaims the reference-script
/// utxo `wallet` itself holds (found the same way `scriptless` finds
/// what to exclude -- any script-bearing utxo among what the wallet
/// can spend) back into an ordinary output at `wallet`'s own change
/// address, destroying the reference script in the process. Unlike
/// `upload`, there's no address to choose: this only ever reclaims a
/// utxo `wallet` already has spending authority over, so it can only
/// ever be one `wallet` itself previously uploaded (or otherwise
/// controls), not an arbitrary address.
pub async fn teardown_reference_script<W: Wallet>(
    wallet: &mut W,
    network: &str,
) -> Result<Hash<32>, Error> {
    let network_parameters =
        NetworkParameters::for_network(network).map_err(|e| Error::Network(e.to_string()))?;
    let change_address = wallet
        .change_address()
        .await
        .map_err(|e| Error::Wallet(e.to_string()))?;
    let utxos = wallet
        .utxos(None)
        .await
        .map_err(|e| Error::Wallet(e.to_string()))?
        .ok_or_else(|| Error::Wallet("wallet reported no coverable utxos".to_string()))?;
    let script_utxo: BTreeMap<Input, Output> = utxos
        .into_iter()
        .filter(|(_, o)| o.script().is_some())
        .take(1)
        .collect();
    if script_utxo.is_empty() {
        return Err(Error::Wallet(
            "wallet holds no reference-script utxo to tear down".to_string(),
        ));
    }

    let inputs = script_utxo.keys().map(|input| (input.clone(), None));
    let mut tx: Transaction<ReadyForSigning> = Transaction::build(
        &network_parameters.protocol_parameters,
        &script_utxo,
        |tx| {
            tx.with_inputs(inputs.to_owned())
                .with_change_strategy(ChangeStrategy::as_last_output(change_address.to_owned()))
                .ok()
        },
    )
    .map_err(|e| Error::Queue(e.to_string()))?;

    let (vkey, sig) = wallet
        .sign_tx(&tx)
        .await
        .map_err(|e| Error::Wallet(e.to_string()))?;
    tx.add_witness(vkey, sig);
    wallet
        .submit(&tx)
        .await
        .map_err(|e| Error::Wallet(e.to_string()))
}

/// A one-off plain payment from `wallet`'s own address to `address` --
/// e.g. seeding a separately-derived wallet (a spawned `subbit-claim`
/// process's own fee wallet) without routing it through a `Ctx`/
/// `Keyring`/queue at all.
pub async fn send_payment<W: Wallet>(
    wallet: &mut W,
    network: &str,
    address: cardano_sdk::Address<kind::Any>,
    lovelace: u64,
) -> Result<Hash<32>, Error> {
    let output = Output::new(address, cardano_sdk::Value::new(lovelace));
    build_sign_submit(wallet, network, vec![output]).await
}

/// One plain tx paying each of `payments` (address, lovelace) from `wallet` -- e.g. fanning
/// a consolidated wallet back out into many UTxOs, so a batched `Open` split across
/// several sub-txs has distinct spendable inputs for each one.
pub async fn send_payments<W: Wallet>(
    wallet: &mut W,
    network: &str,
    payments: Vec<(cardano_sdk::Address<kind::Any>, u64)>,
) -> Result<Hash<32>, Error> {
    let outputs = payments
        .into_iter()
        .map(|(address, lovelace)| Output::new(address, cardano_sdk::Value::new(lovelace)))
        .collect();
    build_sign_submit(wallet, network, outputs).await
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::sync::{Arc, Mutex};

    use cardano_sdk::{Credential, NetworkId, SigningKey, Value};
    use floe_dto_http::health::{HealthResponse, MetricsResponse};
    use floe_dto_http::query::{
        ChainPoint, ReadDataRequest, ReadDataResponse, ReadTxRequest, ReadTxResponse,
        ReadUtxosRequest, ReadUtxosResponse, SearchUtxosRequest, SearchUtxosResponse,
    };
    use floe_dto_http::submit::SubmitTxResponse;
    use subbit_wallet::wallet::embedded::Embedded;

    struct StubBackend {
        utxos: SearchUtxosResponse,
    }

    impl floe_client::Backend for StubBackend {
        async fn read_utxos(
            &mut self,
            _: ReadUtxosRequest,
        ) -> floe_client::Result<ReadUtxosResponse> {
            unimplemented!()
        }
        async fn search_utxos(
            &mut self,
            _: SearchUtxosRequest,
        ) -> floe_client::Result<SearchUtxosResponse, floe_client::search_utxos::Error> {
            Ok(self.utxos.clone())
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
            Ok(SubmitTxResponse { r#ref: vec![] })
        }
        async fn get_health(&mut self) -> floe_client::Result<HealthResponse> {
            unimplemented!()
        }
        async fn get_metrics(&mut self) -> floe_client::Result<MetricsResponse> {
            unimplemented!()
        }
    }

    #[tokio::test]
    async fn upload_builds_signs_and_submits_a_reference_script_tx() {
        let signing_key = SigningKey::from([1u8; 32]);
        let credential = Credential::from_key(Hash::<28>::new(signing_key.to_verification_key()));
        let address: cardano_sdk::Address<kind::Any> =
            cardano_sdk::Address::new(NetworkId::from(cardano_sdk::Network::Preprod), credential)
                .into();

        let utxo = floe_dto_http::query::Utxo {
            txo_ref: floe_dto_http::query::TxoRef {
                hash: [7u8; 32],
                index: 0,
            },
            output: floe_dto_http::cardano::TxOutput {
                address: floe_dto_http::query::Address(address.to_string().parse().unwrap()),
                coin: 50_000_000,
                assets: vec![],
                datum: None,
                script: None,
            },
            block_ref: ChainPoint::default(),
            spent_by: None,
        };
        let backend = StubBackend {
            utxos: SearchUtxosResponse {
                items: vec![utxo],
                ledger_tip: ChainPoint::default(),
                next_token: None,
            },
        };
        let mut wallet = Embedded::new(
            backend,
            signing_key,
            NetworkId::from(cardano_sdk::Network::Preprod),
            None,
        );

        let hash = upload_reference_script(&mut wallet, "preprod", None)
            .await
            .expect("uploading the reference script should succeed with one plain fuel utxo");
        assert_eq!(hash.to_string().len(), 64);
    }

    #[tokio::test]
    async fn upload_targets_an_explicit_address_when_given() {
        let signing_key = SigningKey::from([1u8; 32]);
        let credential = Credential::from_key(Hash::<28>::new(signing_key.to_verification_key()));
        let own_address: cardano_sdk::Address<kind::Any> =
            cardano_sdk::Address::new(NetworkId::from(cardano_sdk::Network::Preprod), credential)
                .into();
        let other_credential = Credential::from_key(Hash::<28>::from([9u8; 28]));
        let other_address: cardano_sdk::Address<kind::Any> = cardano_sdk::Address::new(
            NetworkId::from(cardano_sdk::Network::Preprod),
            other_credential,
        )
        .into();

        let utxo = floe_dto_http::query::Utxo {
            txo_ref: floe_dto_http::query::TxoRef {
                hash: [7u8; 32],
                index: 0,
            },
            output: floe_dto_http::cardano::TxOutput {
                address: floe_dto_http::query::Address(own_address.to_string().parse().unwrap()),
                coin: 50_000_000,
                assets: vec![],
                datum: None,
                script: None,
            },
            block_ref: ChainPoint::default(),
            spent_by: None,
        };
        let backend = StubBackend {
            utxos: SearchUtxosResponse {
                items: vec![utxo],
                ledger_tip: ChainPoint::default(),
                next_token: None,
            },
        };
        let mut wallet = Embedded::new(
            backend,
            signing_key,
            NetworkId::from(cardano_sdk::Network::Preprod),
            None,
        );

        // Just needs to succeed with a different target address than
        // the wallet's own -- `upload_reference_script`'s own change
        // strategy still returns leftover value to the wallet.
        upload_reference_script(&mut wallet, "preprod", Some(other_address))
            .await
            .expect("uploading to an explicit address should still succeed");
    }

    #[tokio::test]
    async fn teardown_reclaims_the_held_reference_script() {
        let signing_key = SigningKey::from([1u8; 32]);
        let credential = Credential::from_key(Hash::<28>::new(signing_key.to_verification_key()));
        let address: cardano_sdk::Address<kind::Any> =
            cardano_sdk::Address::new(NetworkId::from(cardano_sdk::Network::Preprod), credential)
                .into();

        let script_utxo = floe_dto_http::query::Utxo {
            txo_ref: floe_dto_http::query::TxoRef {
                hash: [8u8; 32],
                index: 0,
            },
            output: floe_dto_http::cardano::TxOutput {
                address: floe_dto_http::query::Address(address.to_string().parse().unwrap()),
                coin: 5_000_000,
                assets: vec![],
                datum: None,
                script: Some(floe_dto_http::cardano::Script {
                    lang: floe_dto_http::cardano::ScriptLang::PlutusV3,
                    cbor: VALIDATOR.script.script().to_vec(),
                }),
            },
            block_ref: ChainPoint::default(),
            spent_by: None,
        };
        let backend = StubBackend {
            utxos: SearchUtxosResponse {
                items: vec![script_utxo],
                ledger_tip: ChainPoint::default(),
                next_token: None,
            },
        };
        let mut wallet = Embedded::new(
            backend,
            signing_key,
            NetworkId::from(cardano_sdk::Network::Preprod),
            None,
        );

        let hash = teardown_reference_script(&mut wallet, "preprod")
            .await
            .expect("tearing down the one held reference-script utxo should succeed");
        assert_eq!(hash.to_string().len(), 64);
    }

    /// A `Wallet` double for `sweep` tests: starts with `utxos` at its own `own_address`, and
    /// once `submit` is called the chain moves on (inputs spent, the tx's change output at
    /// `own_address` created), recorded in `spent`, so the `Mule` sees it land. Captures every
    /// submitted transaction so a test can inspect its outputs.
    struct SweepWallet {
        own_address: cardano_sdk::Address<kind::Any>,
        signing_key: SigningKey,
        utxos: BTreeMap<Input, Output>,
        submitted: Arc<Mutex<Vec<Transaction<ReadyForSigning>>>>,
        spent: subbit_wallet::testing::Spent,
    }

    #[derive(Debug, thiserror::Error)]
    #[error("{0}")]
    struct SweepError(String);

    impl subbit_wallet::Classify for SweepError {
        fn rejection(&self) -> subbit_floe::Rejection {
            subbit_floe::Rejection::Refused
        }
    }

    impl Wallet for SweepWallet {
        type Error = SweepError;

        fn network_id(&self) -> impl Future<Output = Result<NetworkId, Self::Error>> {
            std::future::ready(Ok(NetworkId::from(cardano_sdk::Network::Preprod)))
        }

        fn change_address(
            &self,
        ) -> impl Future<Output = Result<cardano_sdk::Address<kind::Any>, Self::Error>> {
            std::future::ready(Ok(self.own_address.clone()))
        }

        fn utxos(
            &mut self,
            _value: Option<Value<u64>>,
        ) -> impl Future<Output = Result<Option<BTreeMap<Input, Output>>, Self::Error>> {
            std::future::ready(Ok(Some(self.utxos.clone())))
        }

        fn sign_tx(
            &self,
            tx: &Transaction<ReadyForSigning>,
        ) -> impl Future<
            Output = Result<(cardano_sdk::VerificationKey, cardano_sdk::Signature), Self::Error>,
        > {
            let verification_key = self.signing_key.to_verification_key();
            let sig = self.signing_key.sign(tx.id());
            std::future::ready(Ok((verification_key, sig)))
        }

        fn submit(
            &mut self,
            tx: &Transaction<ReadyForSigning>,
        ) -> impl Future<Output = Result<Hash<32>, Self::Error>> {
            self.submitted.lock().unwrap().push(tx.clone());
            self.spent.spend_all(tx.inputs(), tx.id());
            // The chain moves on: inputs spent, change output (at our own address) created.
            self.utxos = tx
                .outputs()
                .enumerate()
                .filter(|(_, o)| o.address() == &self.own_address)
                .map(|(ix, o)| (Input::new(tx.id(), ix as u64), o))
                .collect();
            std::future::ready(Ok(Hash::from([0u8; 32])))
        }
    }

    #[tokio::test]
    async fn sweep_leaves_margin_behind_instead_of_draining_the_wallet() {
        let signing_key = SigningKey::from([1u8; 32]);
        let credential = Credential::from_key(Hash::<28>::new(signing_key.to_verification_key()));
        let own_address: cardano_sdk::Address<kind::Any> =
            cardano_sdk::Address::new(NetworkId::from(cardano_sdk::Network::Preprod), credential)
                .into();
        let other_credential = Credential::from_key(Hash::<28>::from([9u8; 28]));
        let target: cardano_sdk::Address<kind::Any> = cardano_sdk::Address::new(
            NetworkId::from(cardano_sdk::Network::Preprod),
            other_credential,
        )
        .into();

        let utxo_input = Input::new(Hash::from([7u8; 32]), 0);
        let utxo_output = Output::new(own_address.clone(), Value::new(50_000_000));
        let submitted = Arc::new(Mutex::new(Vec::new()));
        let spent = subbit_wallet::testing::Spent::default();
        let wallet = SweepWallet {
            own_address: own_address.clone(),
            signing_key,
            utxos: BTreeMap::from([(utxo_input, utxo_output)]),
            submitted: submitted.clone(),
            spent: spent.clone(),
        };

        let margin = 5_000_000;
        let mut wallet = Mule::new(
            wallet,
            spent,
            Policy::DEFAULT,
            subbit_wallet::Clock::manual(),
        );
        let batches = sweep(&mut wallet, "preprod", target.clone(), 10, margin)
            .await
            .expect("sweeping one plain utxo above margin should succeed");
        assert_eq!(batches, 1);

        let txs = submitted.lock().unwrap();
        assert_eq!(txs.len(), 1);
        let tx = &txs[0];
        let outputs: Vec<Output> = tx.outputs().collect();

        let to_target: u64 = outputs
            .iter()
            .filter(|o| o.address() == &target)
            .map(|o| o.value().lovelace())
            .sum();
        let left_behind: u64 = outputs
            .iter()
            .filter(|o| o.address() == &own_address)
            .map(|o| o.value().lovelace())
            .sum();

        assert_eq!(
            to_target,
            50_000_000 - margin,
            "target should receive exactly balance - margin, not the whole balance"
        );
        assert!(
            left_behind > 0,
            "the wallet should keep roughly `margin` behind at its own address instead of \
             sweeping everything to `target`"
        );
    }

    #[tokio::test]
    async fn teardown_without_a_held_reference_script_errors() {
        let signing_key = SigningKey::from([1u8; 32]);
        let backend = StubBackend {
            utxos: SearchUtxosResponse {
                items: vec![],
                ledger_tip: ChainPoint::default(),
                next_token: None,
            },
        };
        let mut wallet = Embedded::new(
            backend,
            signing_key,
            NetworkId::from(cardano_sdk::Network::Preprod),
            None,
        );

        assert!(
            teardown_reference_script(&mut wallet, "preprod")
                .await
                .is_err()
        );
    }
}
