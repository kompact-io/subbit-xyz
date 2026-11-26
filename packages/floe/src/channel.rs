//! Floe utxo -> subbit channel data, with no `cardano-sdk` and no `subbit-tx`.
//! The validator's hash and the min-ada buffer are supplied by the caller
//! (`ChannelSpec`), so this crate has no opinion on which validator it is.

use amaru_kernel::{Address, Credential, StakeReference};
use floe_dto_http::cardano::Multiasset;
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
    #[error("output value is not lovelace plus exactly the channel's asset: {0}")]
    Value(&'static str),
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
        Asset::Lovelace => {
            check_value(&utxo.output.assets, None)?;
            utxo.output.coin.saturating_sub(spec.min_ada_buffer)
        }
        Asset::Native { hash, name } => check_value(
            &utxo.output.assets,
            Some((AsRef::<[u8]>::as_ref(hash), AsRef::<[u8]>::as_ref(name))),
        )?,
    };
    Ok(ParsedChannel {
        stake_hash,
        constants,
        stage,
        amount,
    })
}

/// The output's native assets must be exactly `expected` (positive quantity)
/// and nothing else; returns that quantity (0 when `expected` is `None`).
fn check_value(
    assets: &[Multiasset],
    expected: Option<(&[u8], &[u8])>,
) -> Result<u64, ChannelError> {
    let Some((policy, name)) = expected else {
        return if assets.iter().all(|ma| ma.assets.is_empty()) {
            Ok(0)
        } else {
            Err(ChannelError::Value("unexpected native asset"))
        };
    };
    let mut found = None;
    for ma in assets {
        for a in &ma.assets {
            if ma.policy_id.as_slice() == policy && a.name.as_slice() == name {
                if found.replace(a.quantity).is_some() {
                    return Err(ChannelError::Value("channel asset listed twice"));
                }
            } else {
                return Err(ChannelError::Value("unexpected extra native asset"));
            }
        }
    }
    match found {
        Some(q) if q > 0 => Ok(q),
        Some(_) => Err(ChannelError::Value("channel asset quantity is zero")),
        None => Err(ChannelError::Value("channel asset missing")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use floe_dto_http::cardano::Asset as A;

    fn ma(p: u8, names: &[(&[u8], u64)]) -> Multiasset {
        Multiasset {
            policy_id: vec![p; 28],
            assets: names
                .iter()
                .map(|(n, q)| A {
                    name: n.to_vec(),
                    quantity: *q,
                })
                .collect(),
        }
    }
    const P: [u8; 28] = [1; 28];
    fn want() -> Option<(&'static [u8], &'static [u8])> {
        Some((&P, b"tok"))
    }
    fn is_value_err(r: Result<u64, ChannelError>) -> bool {
        matches!(r, Err(ChannelError::Value(_)))
    }

    #[test]
    fn lovelace_only_ok() {
        assert_eq!(check_value(&[], None).unwrap(), 0);
    }
    #[test]
    fn lovelace_with_stray_asset() {
        assert!(is_value_err(check_value(&[ma(1, &[(b"x", 1)])], None)));
    }
    #[test]
    fn native_ok() {
        assert_eq!(check_value(&[ma(1, &[(b"tok", 7)])], want()).unwrap(), 7);
    }
    #[test]
    fn native_missing() {
        assert!(is_value_err(check_value(&[], want())));
    }
    #[test]
    fn native_extra_other_policy() {
        let v = [ma(1, &[(b"tok", 7)]), ma(2, &[(b"tok", 1)])];
        assert!(is_value_err(check_value(&v, want())));
    }
    #[test]
    fn native_extra_same_policy_other_name() {
        let v = [ma(1, &[(b"tok", 7), (b"oth", 1)])];
        assert!(is_value_err(check_value(&v, want())));
    }
}
