//! A tx's block footprint (size, declared ex-units, fee), read off the tx itself.

use cardano_sdk::{Hash, Transaction, cbor::ToCbor, transaction::state::ReadyForSigning};
use minicbor::{Decoder, data::Type};

/// `steps`/`mem`: summed declared `ExUnits`. `size`: full CBOR, witnesses included.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Footprint {
    pub size: usize,
    pub steps: u64,
    pub mem: u64,
    pub fee: u64,
}

impl Footprint {
    /// Panics if the tx's CBOR does not decode: we built it, so that is a bug.
    pub fn of(tx: &Transaction<ReadyForSigning>) -> Self {
        let cbor = tx.to_cbor();
        let (mem, steps) = ex_units(&cbor).expect("a tx we built decodes as a tx");
        Self {
            size: cbor.len(),
            steps,
            mem,
            fee: tx.fee(),
        }
    }
}

/// What [`super::Event::InBlock`] carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Landed {
    pub id: Hash<32>,
    pub height: u64,
    #[cfg_attr(feature = "serde", serde(flatten))]
    pub footprint: Footprint,
}

/// `(mem, steps)` summed over redeemers (witness key 5), Conway map
/// `{[tag, index] => [data, [mem, steps]]}` or legacy list `[[tag, index, data, [mem, steps]]]`.
fn ex_units(tx: &[u8]) -> Result<(u64, u64), minicbor::decode::Error> {
    let mut d = Decoder::new(tx);
    d.array()?;
    d.skip()?; // body
    let mut total = (0u64, 0u64);
    let entries = d.map()?;
    for_each(&mut d, entries, |d| {
        if d.u64()? != 5 {
            return d.skip();
        }
        match d.datatype()? {
            Type::Map | Type::MapIndef => {
                let n = d.map()?;
                for_each(d, n, |d| {
                    d.skip()?; // [tag, index]
                    d.array()?;
                    d.skip()?; // data
                    add(&mut total, read_units(d)?);
                    Ok(())
                })
            }
            _ => {
                let n = d.array()?;
                for_each(d, n, |d| {
                    d.array()?;
                    d.skip()?; // tag
                    d.skip()?; // index
                    d.skip()?; // data
                    add(&mut total, read_units(d)?);
                    Ok(())
                })
            }
        }
    })?;
    Ok(total)
}

fn read_units(d: &mut Decoder<'_>) -> Result<(u64, u64), minicbor::decode::Error> {
    d.array()?;
    Ok((d.u64()?, d.u64()?))
}

fn add(total: &mut (u64, u64), (mem, steps): (u64, u64)) {
    total.0 += mem;
    total.1 += steps;
}

/// `len` `None`: indefinite, ended by a break.
fn for_each<'b>(
    d: &mut Decoder<'b>,
    len: Option<u64>,
    mut f: impl FnMut(&mut Decoder<'b>) -> Result<(), minicbor::decode::Error>,
) -> Result<(), minicbor::decode::Error> {
    match len {
        Some(n) => (0..n).try_for_each(|_| f(d)),
        None => {
            while d.datatype()? != Type::Break {
                f(d)?;
            }
            d.skip()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encode(f: impl FnOnce(&mut minicbor::Encoder<&mut Vec<u8>>)) -> Vec<u8> {
        let mut buf = Vec::new();
        f(&mut minicbor::Encoder::new(&mut buf));
        buf
    }

    #[test]
    fn sums_redeemers_in_map_form() {
        let tx = encode(|e| {
            e.array(4).unwrap();
            e.map(0).unwrap(); // body
            e.map(2).unwrap();
            e.u64(0).unwrap().array(0).unwrap(); // vkey witnesses
            e.u64(5).unwrap().map(2).unwrap();
            for (i, (mem, steps)) in [(10u64, 100u64), (5, 50)].into_iter().enumerate() {
                e.array(2).unwrap().u8(0).unwrap().u64(i as u64).unwrap();
                e.array(2).unwrap().u8(0).unwrap();
                e.array(2).unwrap().u64(mem).unwrap().u64(steps).unwrap();
            }
            e.bool(true).unwrap().null().unwrap();
        });
        assert_eq!(ex_units(&tx).unwrap(), (15, 150));
    }

    #[test]
    fn sums_redeemers_in_list_form_and_none_is_zero() {
        let tx = encode(|e| {
            e.array(4).unwrap();
            e.map(0).unwrap();
            e.map(1).unwrap();
            e.u64(5).unwrap().array(1).unwrap();
            e.array(4)
                .unwrap()
                .u8(0)
                .unwrap()
                .u8(0)
                .unwrap()
                .u8(0)
                .unwrap();
            e.array(2).unwrap().u64(7).unwrap().u64(70).unwrap();
            e.bool(true).unwrap().null().unwrap();
        });
        assert_eq!(ex_units(&tx).unwrap(), (7, 70));
        let none = encode(|e| {
            e.array(4).unwrap().map(0).unwrap().map(0).unwrap();
            e.bool(true).unwrap().null().unwrap();
        });
        assert_eq!(ex_units(&none).unwrap(), (0, 0));
    }
}
