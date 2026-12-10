use cardano_sdk::{Hash, Output, Value, cbor::ToCbor};
use minicbor::{Decode, Encode};
use subbit_core::{Hash28, Iou};
use subbit_l1_dto::{Asset, Constants, Datum, Stage};

use crate::{
    Bounds, MIN_ADA_BUFFER, VALIDATOR, Variables, iou,
    step::{self, Want, Will, WillCont, WillEol},
    variables,
};

#[derive(Debug, Clone, PartialEq, Encode, Decode)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Channel {
    #[n(0)]
    constants: Constants,
    #[n(1)]
    variables: Variables,
}

/// The channel, unchanged, with the error that rejected the transition.
type Failed<T = Channel> = Box<(T, step::Error)>;

#[derive(Debug, Clone, thiserror::Error)]
pub enum FromOutputError {
    #[error("Expect Shelley Address")]
    ShelleyAddress,
    #[error("Expect Script Payment Credential")]
    ScriptCredential,
    #[error("Expect Konduit Payment Credential")]
    KonduitCredential,
    #[error("Expect datum")]
    Datum,
    #[error("Expect Inline datum")]
    Inline,
    #[error("Failed to parse datum: {0}")]
    ParseDatum(String),
    #[error("Own hash is wrong")]
    OwnHash,
}

impl TryFrom<&Output> for Channel {
    type Error = FromOutputError;

    fn try_from(output: &Output) -> Result<Self, Self::Error> {
        let Some(address) = output.address().as_shelley() else {
            return Err(FromOutputError::ShelleyAddress);
        };
        let Some(hash) = address.payment().as_script() else {
            return Err(FromOutputError::ScriptCredential);
        };
        if hash != VALIDATOR.hash {
            return Err(FromOutputError::KonduitCredential);
        }
        let Some(datum) = output.datum() else {
            return Err(FromOutputError::Datum);
        };
        let cardano_sdk::Datum::Inline(data) = datum else {
            return Err(FromOutputError::Inline);
        };
        let Datum {
            own_hash,
            constants,
            stage,
        } = minicbor::decode(&data.to_cbor())
            .map_err(|err| FromOutputError::ParseDatum(err.to_string()))?;
        if <[u8; 28]>::from(own_hash) != <[u8; 28]>::from(VALIDATOR.hash) {
            return Err(FromOutputError::OwnHash);
        }
        let value = output.value();
        let amount = match constants.asset() {
            Asset::Lovelace => value.lovelace().saturating_sub(MIN_ADA_BUFFER),
            Asset::Native { hash, name } => value
                .assets()
                .get(&Hash::<28>::from(<[u8; 28]>::from(*hash)))
                .and_then(|t| t.get(name))
                .copied()
                .unwrap_or(0),
        };
        let variables = Variables::new(amount, stage);
        Ok(Self {
            constants,
            variables,
        })
    }
}

impl Channel {
    pub fn new(constants: Constants, variables: Variables) -> Self {
        Self {
            constants,
            variables,
        }
    }

    pub fn constants(&self) -> &Constants {
        &self.constants
    }

    pub fn keytag(&self) -> String {
        self.constants.keytag()
    }

    pub fn variables(&self) -> &Variables {
        &self.variables
    }

    /// `saturating_add` mirrors the `saturating_sub` in `TryFrom<&Output>`.
    pub fn buffered_value(&self) -> Value<u64> {
        let amount = self.variables().amount();
        if let Asset::Native { hash, name } = self.constants().asset() {
            Value::new(MIN_ADA_BUFFER).with_assets([(
                Hash::<28>::from(<[u8; 28]>::from(*hash)),
                [(name.clone(), amount)],
            )])
        } else {
            Value::new(amount.saturating_add(MIN_ADA_BUFFER))
        }
    }

    pub fn datum(&self) -> Datum {
        Datum {
            own_hash: Hash28::from(<[u8; 28]>::from(VALIDATOR.hash)),
            constants: self.constants.clone(),
            stage: self.variables.stage().clone(),
        }
    }

    /// CBOR size of this channel's output, measured by encoding the real shape
    /// (network only changes a nibble, so any network works).
    pub fn size_estimate(&self) -> usize {
        let address = crate::validator::address(
            cardano_sdk::NetworkId::from(cardano_sdk::PublicNetwork::Preprod),
            None,
        );
        let output = Output::new(address.into(), self.buffered_value())
            .with_datum(crate::to_plutus_data(self.datum()));
        output.to_cbor().len()
    }

    pub fn can(&self) -> Vec<crate::step::Can> {
        use crate::step::Can;
        match self.variables.stage() {
            Stage::Opened { .. } => {
                let available = self.variables.amount();
                vec![Can::Add, Can::Sub { available }, Can::Close]
            }
            Stage::Closed { elapse_at, .. } => {
                let available = self.variables.amount();
                vec![
                    Can::Settle {
                        before: *elapse_at,
                        available,
                    },
                    Can::Elapse { after: *elapse_at },
                ]
            }
            Stage::Settled => vec![Can::End],
        }
    }

    fn try_step<F, T>(mut self, f: F) -> Result<(Self, T), Failed>
    where
        F: FnOnce(&Self) -> Result<(Variables, T), step::Error>,
    {
        match f(&self) {
            Ok((variables, extra)) => {
                self.variables = variables;
                Ok((self, extra))
            }
            Err(err) => Err(self.fail(err)),
        }
    }

    fn try_verify(&self, iou: &Iou) -> Result<(), iou::Error> {
        if subbit_core::crypto::verify_iou(self.constants.iou_key(), self.constants.tag(), iou) {
            Ok(())
        } else {
            Err(iou::Error)
        }
    }

    fn fail<E: Into<step::Error>>(self, err: E) -> Failed {
        Box::new((self, err.into()))
    }

    /// `bounds` is the tx's one validity window: a `Close`'s `upper` (and the
    /// `elapse_at` it commits to) and an `Elapse`'s `lower` are taken from it
    /// verbatim. Only those two look at it.
    ///
    /// Missing the needed side, a stage-matching `Close`/`Elapse` returns
    /// `step::Error::Bound`: "not yet decidable", never "invalid" (how
    /// `propose_ref`/`evict_invalid` treat it). With real bounds a `Close`
    /// always succeeds; an `Elapse` fails until `lower` passes `elapse_at`.
    pub fn try_will(self, want: Want, bounds: &Bounds) -> Result<Will, Failed> {
        match want {
            Want::Add { amount } => self
                .try_step(|c| Ok((c.variables.add(amount)?, ())))
                .map(|(channel, ())| Will::cont(channel, WillCont::add(amount))),

            Want::Sub { iou } => {
                self.try_verify(&iou)
                    .map_err(|err| self.clone().fail(err))?;
                self.try_step(|c| c.variables.sub(iou.amount()).map_err(step::Error::from))
                    .map(|(channel, gain)| Will::cont(channel, WillCont::sub(iou, gain)))
            }

            Want::Close => {
                let Some(upper) = bounds.upper else {
                    return if self.variables.stage().is_opened() {
                        Err(self.fail(step::Error::Bound {
                            reason: "Close needs an upper bound",
                        }))
                    } else {
                        let err = variables::Error::pair(self.variables.stage().label(), "Close");
                        Err(self.fail(err))
                    };
                };
                self.try_step(|c| Ok((c.variables.close(&upper, c.constants.close_period())?, ())))
                    .map(|(channel, ())| Will::cont(channel, WillCont::close()))
            }

            Want::Settle { iou } => {
                self.try_verify(&iou)
                    .map_err(|err| self.clone().fail(err))?;
                self.try_step(|c| c.variables.settle(iou.amount()).map_err(step::Error::from))
                    .map(|(channel, gain)| Will::cont(channel, WillCont::settle(iou, gain)))
            }

            Want::Elapse => {
                let Some(lower) = bounds.lower else {
                    return if matches!(self.variables.stage(), Stage::Closed { .. }) {
                        Err(self.fail(step::Error::Bound {
                            reason: "Elapse needs a lower bound",
                        }))
                    } else {
                        let err = variables::Error::pair(self.variables.stage().label(), "Elapse");
                        Err(self.fail(err))
                    };
                };
                self.variables
                    .elapse(&lower)
                    .map_err(|err| self.fail(err))?;
                Ok(Will::eol(WillEol::elapse()))
            }

            Want::End => {
                self.variables.end().map_err(|err| self.fail(err))?;
                Ok(Will::eol(WillEol::end()))
            }
        }
    }
}
