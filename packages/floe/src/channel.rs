//! Floe utxo -> subbit channel data, with no `cardano-sdk` and no `subbit-tx`.
//! The validator's hash and the min-ada buffer are supplied by the caller
//! (`ChannelSpec`), so this crate has no opinion on which validator it is.

use amaru_kernel::{Address, Credential, StakeReference};
use floe_dto_http::query::Utxo;
use subbit_l1_dto::{Asset, Constants, Datum, Stage};

/// What identifies a subbit channel on chain.
#[derive(Debug, Clone, Copy)]
pub struct ChannelSpec {
    pub validator_hash: [u8; 28],
    /// Lovelace held back from a lovelace-denominated channel's amount.
    pub min_ada_buffer: u64,
}

#[derive(Debug, thiserror::Error)]
pub enum ChannelError {
    #[error("non-Shelley address, or no payment credential")]
    Address,
    #[error("payment credential does not match the subbit validator")]
    Credential,
    #[error("missing or unresolved inline datum")]
    Datum,
    #[error("failed to parse datum: {0}")]
    ParseDatum(String),
    #[error("datum own_hash does not match the subbit validator")]
    OwnHash,
}

#[derive(Debug, Clone)]
pub struct ParsedChannel {
    pub stake_hash: Option<[u8; 28]>,
    pub constants: Constants,
    pub stage: Stage,
    pub amount: u64,
}

fn hash28(h: impl AsRef<[u8]>) -> Option<[u8; 28]> {
    h.as_ref().try_into().ok()
}

/// Payment part must specifically be a *Script* credential: a bare hash match
/// (ignoring Key vs Script) isn't safe to trust.
type Hash28 = Option<[u8; 28]>;

fn credentials(addr: &Address) -> Option<(Hash28, Hash28)> {
    let Address::Shelley(s) = addr else {
        return None;
    };
    let pay_hash = match s.payment() {
        Credential::ScriptHash(h) => hash28(h),
        Credential::KeyHash(_) => None,
    };
    let stake_hash = match s.delegation() {
        Some(StakeReference::Credential(Credential::KeyHash(h) | Credential::ScriptHash(h))) => {
            hash28(h)
        }
        Some(StakeReference::Pointer(_)) | None => None,
    };
    Some((pay_hash, stake_hash))
}

pub fn parse_channel(utxo: &Utxo, spec: &ChannelSpec) -> Result<ParsedChannel, ChannelError> {
    let (pay_hash, stake_hash) =
        credentials(&utxo.output.address.0).ok_or(ChannelError::Address)?;
    if pay_hash != Some(spec.validator_hash) {
        return Err(ChannelError::Credential);
    }
    let cbor = utxo
        .output
        .datum
        .as_ref()
        .and_then(|d| d.original_cbor.as_deref())
        .ok_or(ChannelError::Datum)?;
    let Datum {
        own_hash,
        constants,
        stage,
    } = minicbor::decode(cbor).map_err(|e| ChannelError::ParseDatum(e.to_string()))?;
    if <[u8; 28]>::from(own_hash) != spec.validator_hash {
        return Err(ChannelError::OwnHash);
    }
    let amount = match constants.asset() {
        Asset::Lovelace => utxo.output.coin.saturating_sub(spec.min_ada_buffer),
        Asset::Native { hash, name } => utxo
            .output
            .assets
            .iter()
            .find(|ma| ma.policy_id.as_slice() == AsRef::<[u8]>::as_ref(hash))
            .and_then(|ma| ma.assets.iter().find(|a| &a.name == name))
            .map(|a| a.quantity)
            .unwrap_or(0),
    };
    Ok(ParsedChannel {
        stake_hash,
        constants,
        stage,
        amount,
    })
}
