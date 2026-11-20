//! Floe DTO -> `cardano_sdk` types. Pure conversion plus the two fetch helpers
//! built on it.

use std::collections::BTreeMap;
use std::str::FromStr;

use cardano_sdk::{
    Address, Hash, Input, Output, PlutusData, PlutusScript, PlutusVersion, Value, address::kind,
};
use floe_client::Backend;
use floe_dto_http::query::{TxoRef, Utxo};

use super::reject::OutRef;
use crate::search;

#[derive(Debug, thiserror::Error)]
pub enum OutputError {
    #[error("unsupported address (not Shelley/Byron)")]
    Address,
    #[error("asset policy id is not 28 bytes")]
    PolicyId,
    #[error("failed to decode inline datum: {0}")]
    Datum(String),
    #[error(
        "unsupported reference script language: {0:?} -- cardano_sdk::PlutusScript only represents V1/V2/V3"
    )]
    ScriptLang(floe_dto_http::cardano::ScriptLang),
}

/// Full-fidelity conversion of a Floe `TxOutput`: address, value (incl. native
/// assets), datum and reference script, byte for byte. Must round-trip `script`
/// faithfully (generic script discovery depends on it). Bech32 text bridges
/// `amaru_kernel`'s `Address` and `cardano_sdk`'s own (pallas-backed) one.
/// `ScriptLang`'s discriminant is the real lang-tag byte; Native/PlutusV4 have
/// no `PlutusVersion`, so they error rather than silently dropping the script.
pub fn to_output(output: &floe_dto_http::cardano::TxOutput) -> Result<Output, OutputError> {
    let bech32 = output.address.0.to_bech32().ok_or(OutputError::Address)?;
    let address = Address::<kind::Any>::from_str(&bech32).map_err(|_| OutputError::Address)?;

    let assets = output
        .assets
        .iter()
        .map(|ma| {
            let policy: [u8; 28] = ma
                .policy_id
                .as_slice()
                .try_into()
                .map_err(|_| OutputError::PolicyId)?;
            let names = ma
                .assets
                .iter()
                .map(|a| (a.name.clone(), a.quantity))
                .collect::<Vec<_>>();
            Ok((Hash::<28>::from(policy), names))
        })
        .collect::<Result<Vec<_>, OutputError>>()?;

    let mut out = Output::new(address, Value::new(output.coin).with_assets(assets));

    if let Some(datum) = &output.datum {
        out = match &datum.original_cbor {
            Some(bytes) => {
                let data: PlutusData =
                    minicbor_old::decode(bytes).map_err(|e| OutputError::Datum(e.to_string()))?;
                out.with_datum(data)
            }
            None => out.with_datum_hash(Hash::<32>::from(datum.hash)),
        };
    }

    if let Some(script) = &output.script {
        let version = PlutusVersion::try_from(script.lang as u8)
            .map_err(|_| OutputError::ScriptLang(script.lang))?;
        out = out.with_plutus_script(PlutusScript::new(version, script.cbor.clone()));
    }

    Ok(out)
}

pub fn to_input(txo_ref: &TxoRef) -> Input {
    Input::new(Hash::<32>::from(txo_ref.hash), txo_ref.index as u64)
}

pub fn to_txo_ref(input: &Input) -> TxoRef {
    TxoRef {
        hash: <[u8; 32]>::from(input.transaction_id()),
        index: input.output_index() as u16,
    }
}

pub fn to_input_output(utxo: &Utxo) -> Result<(Input, Output), OutputError> {
    Ok((to_input(&utxo.txo_ref), to_output(&utxo.output)?))
}

/// Newtype-free conversion for a classified rejection's input.
pub fn out_ref_to_input(r: &OutRef) -> Input {
    Input::new(Hash::<32>::from(r.tx_hash), r.index)
}

/// Live utxos at `pay_hash` as a spendable map; any that fail to convert are
/// skipped.
pub async fn live_map(
    client: &mut impl Backend,
    pay_hash: [u8; 28],
    stake_hash: Option<[u8; 28]>,
) -> floe_client::Result<BTreeMap<Input, Output>> {
    Ok(search::search_live(client, pay_hash, stake_hash)
        .await?
        .iter()
        .filter_map(|u| to_input_output(u).ok())
        .collect())
}

/// Locates a reference script among the live utxos at `host_pay_hash`, by exact
/// match against the known `script`'s bytes (not by re-hashing Floe's copy).
pub async fn find_ref_script(
    client: &mut impl Backend,
    host_pay_hash: [u8; 28],
    script: &PlutusScript,
) -> floe_client::Result<Option<(Input, Output)>> {
    for utxo in &search::search_live(client, host_pay_hash, None).await? {
        let matches = utxo
            .output
            .script
            .as_ref()
            .is_some_and(|s| s.cbor.as_slice() == script.script());
        if matches && let Ok(output) = to_output(&utxo.output) {
            return Ok(Some((
                to_input(&utxo.txo_ref),
                output.with_plutus_script(script.clone()),
            )));
        }
    }
    Ok(None)
}
